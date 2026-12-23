//! Undo: the completed journal is the undo record, run backwards through the
//! same destructive machinery as a forward operation (PLAN §5.4, §3.8).
//!
//! The rules, per the undo table of §3.8:
//!
//! - **Copy** — delete the copies that are still unchanged since we wrote
//!   them. Ownership is proven the way the review demands (§4): the recorded
//!   destination identity and the recorded content fingerprint must both
//!   match; changed or replaced copies are kept and listed.
//! - **Move** — move back. A source the operation did not delete keeps its place, and
//!   its copy goes only while that source is there with the copy's content; sources it
//!   did delete are recreated, including folders that must be rebuilt ("a source
//!   folder is gone: recreate it").
//! - **Rename** — rename back, if it is still the file the plan renamed. An old name
//!   that is taken again is kept and listed (the "ask" of the table is the caller's
//!   next step).
//! - **New folder** — delete it if still empty; otherwise kept and listed.
//!
//! An interrupted run may have done more than its journal shows. What the disk proves
//! to be such a step is undone with the rest; what only might be one is kept and
//! listed. The undo is complete only when nothing is kept.
//!
//! Every destructive step the undo takes is journalled into its own undo
//! journal through the same verified-delete primitive the forward engine
//! uses ([`super::run`]'s `delete_source_verified`), so a crash during an
//! undo leaves the same kind of truthful record as any other operation.
//!
//! Source folders a move removed come back too, empty ones included, and take their
//! dates and attributes back after everything is in them.
//!
//! Known gaps, honestly: the 30-day history and the Operations panel are later
//! slices; undoing an undo is not this slice's job — it needs the undo journal to
//! carry its own plan record first.

use super::fs::{ContentFingerprint, CopyProgress, Flow, Fs};
use super::journal::{JournalWriter, Record, read_journal_checked};
use super::plan::Step;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Why an undo could not run or could not finish cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoError {
    /// Another process owns the journal: the operation is still running.
    InUse(PathBuf),
    /// Nothing to undo: the journal is missing, empty, or has no valid header.
    NothingToUndo(PathBuf),
    /// The undo journal failed mid-way. The undo journal records what was
    /// done; destructive work stopped at the failure (PLAN §5.4).
    Journal(String),
    /// A forward journal written by a keep-both decision recorded a rename
    /// this reader could not reconcile with its plan step.
    MalformedJournal(String),
}

impl core::fmt::Display for UndoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            UndoError::InUse(path) => {
                write!(f, "the operation is still running: {}", path.display())
            }
            UndoError::NothingToUndo(path) => {
                write!(f, "nothing to undo at {}", path.display())
            }
            UndoError::Journal(what) => write!(f, "the undo journal failed: {what}"),
            UndoError::MalformedJournal(what) => write!(f, "journal unreadable: {what}"),
        }
    }
}

/// What happened to one reversed item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemOutcome {
    /// Undone: the tree is as it was before this item's effect.
    Restored,
    /// Left alone, with the reason. The item is never silently discarded.
    Kept { path: PathBuf, reason: String },
}

/// The result of one undo run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoOutcome {
    pub restored: usize,
    pub kept: Vec<ItemOutcome>,
    /// Nothing was kept: the tree is as it was before the operation.
    pub completed: bool,
}

impl UndoOutcome {
    /// Plain per-item results for the Operations panel's later slices.
    pub fn kept_reasons(&self) -> Vec<(PathBuf, String)> {
        self.kept
            .iter()
            .filter_map(|kept| match kept {
                ItemOutcome::Kept { path, reason } => Some((path.clone(), reason.clone())),
                ItemOutcome::Restored => None,
            })
            .collect()
    }
}

/// One reversed action, built by walking the forward journal and executed in
/// reverse completion order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum UndoAction {
    /// Delete one copy the forward operation wrote, if still unchanged.
    DeleteCopy {
        path: PathBuf,
        identity: Option<super::fs::FileIdentity>,
        fingerprint: Option<Vec<u8>>,
        /// The source the copy was made from, when it was to be moved: it must be
        /// there, with the copy's content, or the copy is what is left of the file.
        source: Option<PathBuf>,
    },
    /// Move one verified copy back to its source (whose deletion the forward
    /// operation journalled).
    MoveBack {
        copy: PathBuf,
        source: PathBuf,
        identity: Option<super::fs::FileIdentity>,
        fingerprint: Option<Vec<u8>>,
    },
    /// Rename back. `identity` is the file the plan renamed, where it had one.
    RenameBack {
        from: PathBuf,
        to: PathBuf,
        identity: Option<super::fs::FileIdentity>,
    },
    /// Remove a folder the operation created, if still empty.
    RemoveCreatedDir { path: PathBuf },
}

/// The forward journal's per-step state, enough to build the inverse.
#[derive(Clone, Default)]
struct ForwardStep {
    planned_source: Option<PathBuf>,
    planned_destination: Option<PathBuf>,
    actual_destination: Option<PathBuf>,
    destination_identity: Option<super::fs::FileIdentity>,
    fingerprint: Option<Vec<u8>>,
    deleted_source: bool,
    source_path: Option<PathBuf>,
    is_move: bool,
    /// The run journalled how this step ended, whichever way.
    recorded: bool,
    /// The run left something at this step's name that it could not account for.
    uncertain: bool,
}

/// Undo a completed or interrupted operation by running its journal backwards.
///
/// `original_journal` is the operation's journal; `undo_journal` receives the
/// undo's own truthful record. `now` drives the undo journal's batching the
/// same way an execute call does.
pub fn undo(
    fs: &mut dyn Fs,
    original_journal: &Path,
    undo_journal: &Path,
    now: Instant,
) -> Result<UndoOutcome, UndoError> {
    fs.journal_claim(original_journal).map_err(|error| {
        if error.kind() == io::ErrorKind::ResourceBusy {
            UndoError::InUse(original_journal.to_path_buf())
        } else {
            UndoError::Journal(format_io(original_journal, &error))
        }
    })?;
    let (entries, end) = read_journal_checked(fs, original_journal)
        .map_err(|error| UndoError::Journal(format_io(original_journal, &error)))?;
    if let super::journal::JournalEnd::UnknownRecord { seq, kind } = end {
        return Err(UndoError::MalformedJournal(format!(
            "{}: record {} has the unknown kind '{}'; a newer build wrote this journal",
            original_journal.display(),
            seq,
            kind
        )));
    }
    let mut header_kind = None;
    let mut plan_steps: Vec<Step> = Vec::new();
    let mut steps: Vec<ForwardStep> = Vec::new();
    let mut actions: Vec<UndoAction> = Vec::new();
    // Source folders the forward move removed, with the times that rode on
    // their DirRemoved records: move-back recreates them as they were.
    let mut dir_info: BTreeMap<PathBuf, (super::fs::Times, super::fs::Attrs)> = Default::default();
    // Items decided against at build time (an uncertain-fate move copy that
    // must stay), reported before any action runs.
    let mut pre_kept: Vec<ItemOutcome> = Vec::new();
    // The plan's steps with the names the run really used, for the steps it did not
    // get to record.
    let mut working: Vec<Step> = Vec::new();
    let mut done_recorded = false;

    for entry in &entries {
        match &entry.record {
            Record::Header { kind } => header_kind = Some(*kind),
            Record::Plan { steps: planned } => {
                plan_steps = planned.clone();
                working = planned.clone();
                steps = vec![ForwardStep::default(); planned.len()];
                for (index, step) in planned.iter().enumerate() {
                    if let Step::CopyFile {
                        source,
                        destination,
                        verify,
                        ..
                    } = step
                    {
                        steps[index].planned_source = Some(source.clone());
                        steps[index].planned_destination = Some(destination.clone());
                        steps[index].actual_destination = Some(destination.clone());
                        steps[index].is_move = *verify;
                    }
                    if let Step::DeleteSource { source, .. } = step {
                        steps[index].source_path = Some(source.clone());
                    }
                }
            }
            Record::DestIdentity { step, identity } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.destination_identity = Some(*identity);
                }
            }
            Record::Copied {
                step, fingerprint, ..
            } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.fingerprint = Some(fingerprint.clone());
                    slot.recorded = true;
                }
            }
            Record::DeleteIntent { step, source, .. } => {
                // The record carries the DeleteSource step's index, not the
                // copy's; link them by the source path both name.
                if let Some(Step::DeleteSource {
                    source: planned, ..
                }) = plan_steps.get(*step)
                    && let Some(slot) = steps
                        .iter_mut()
                        .find(|slot| slot.planned_source.as_ref() == Some(planned))
                {
                    slot.source_path = Some(PathBuf::from(source));
                }
            }
            Record::SourceDeleted { step } => {
                if let Some(Step::DeleteSource {
                    source: planned, ..
                }) = plan_steps.get(*step)
                    && let Some(slot) = steps
                        .iter_mut()
                        .find(|slot| slot.planned_source.as_ref() == Some(planned))
                {
                    slot.deleted_source = true;
                }
            }
            Record::Retargeted { step, from, to } => {
                // A keep-both decision moved a step's planned destination to
                // a fresh name before anything was written there. The
                // runner rewrote every later step's destination in memory,
                // but the journal's Plan record keeps the planned paths —
                // so here the same rewrite is applied to every slot whose
                // destination lives under the old root, the step's own
                // destination included. For a folder root this moves all
                // the children; for a single file, just that file. Steps before
                // this one had already run, at the old name.
                let from_path = PathBuf::from(from);
                let to_path = PathBuf::from(to);
                let rewrite = |dest: &mut Option<PathBuf>| {
                    if let Some(path) = dest
                        && let Ok(tail) = path.strip_prefix(&from_path)
                    {
                        // An empty tail means the path IS the prefix;
                        // joining it would leave a trailing separator.
                        *path = if tail.as_os_str().is_empty() {
                            to_path.clone()
                        } else {
                            to_path.join(tail)
                        };
                    }
                };
                for slot in steps.iter_mut().skip(*step) {
                    rewrite(&mut slot.planned_destination);
                    rewrite(&mut slot.actual_destination);
                }
                for planned in working.iter_mut().skip(*step) {
                    planned.retarget(&from_path, &to_path);
                }
            }
            Record::Renamed { step, from, to } => {
                // A real filesystem rename (a same-volume move, a rename
                // request, or a case-only step): undo renames it back.
                if let Some(slot) = steps.get_mut(*step)
                    && slot.planned_destination.is_none()
                {
                    slot.recorded = true;
                    let identity = match plan_steps.get(*step) {
                        Some(Step::Rename {
                            source_identity, ..
                        }) => *source_identity,
                        _ => None,
                    };
                    actions.push(UndoAction::RenameBack {
                        from: PathBuf::from(to),
                        to: PathBuf::from(from),
                        identity,
                    });
                }
            }
            Record::FolderCreated { step, path } => {
                actions.push(UndoAction::RemoveCreatedDir {
                    path: PathBuf::from(path),
                });
                if let Some(slot) = steps.get_mut(*step) {
                    slot.recorded = true;
                }
            }
            Record::FolderMerged {
                step,
                path,
                in_doubt,
            } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.recorded = true;
                }
                if *in_doubt && fs.stat(Path::new(path)).is_ok() {
                    pre_kept.push(ItemOutcome::Kept {
                        path: PathBuf::from(path),
                        reason: FOLDER_IN_DOUBT.to_string(),
                    });
                }
            }
            Record::LeftOut {
                step: Some(step), ..
            } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.recorded = true;
                }
            }
            Record::UncertainFile { step, .. } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.uncertain = true;
                }
            }
            Record::Done { .. } => done_recorded = true,
            Record::DirRemoved {
                step,
                path,
                times,
                attrs,
            } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.recorded = true;
                }
                // A source folder the forward move emptied and removed: its
                // times and attributes ride on the record, so a move-back can recreate it
                // as it was (review §4, gate 25's shape).
                dir_info.insert(PathBuf::from(path), (*times, *attrs));
            }
            _ => {}
        }
    }

    let kind =
        header_kind.ok_or_else(|| UndoError::NothingToUndo(original_journal.to_path_buf()))?;
    if plan_steps.is_empty() {
        // A plan record with steps is required to know destinations; a journal
        // without one is a header-only fragment and not undoable.
        return Err(UndoError::NothingToUndo(original_journal.to_path_buf()));
    }

    let mut found = find_unrecorded(fs, &working, &steps, kind, done_recorded);
    actions.append(&mut found.actions);
    pre_kept.append(&mut found.kept);
    for (path, info) in found.removed_dirs {
        dir_info.entry(path).or_insert(info);
    }

    // Copy and move steps: one action per completed copy, in forward order.
    for slot in &steps {
        let Some(destination) = slot.actual_destination.clone() else {
            continue;
        };
        if slot.is_move && slot.deleted_source {
            let source = slot.source_path.clone().ok_or_else(|| {
                UndoError::MalformedJournal(
                    "a step deleted a source the plan never named".to_string(),
                )
            })?;
            actions.push(UndoAction::MoveBack {
                copy: destination,
                source,
                identity: slot.destination_identity,
                fingerprint: slot.fingerprint.clone(),
            });
        } else if slot.fingerprint.is_some() {
            // A copy that completed (plain copy, verify-move whose source
            // delete never ran, or retargeted copy). For a move whose source
            // deletion is NOT recorded, the source decides: gone or changed, the
            // verified copy is possibly the only surviving data and stays, kept and
            // reported (review §4).
            actions.push(UndoAction::DeleteCopy {
                path: destination,
                identity: slot.destination_identity,
                fingerprint: slot.fingerprint.clone(),
                source: slot.is_move.then(|| slot.planned_source.clone()).flatten(),
            });
        }
    }

    // Reverse completion order: last thing done is the first thing undone.
    actions.reverse();

    let mut writer = JournalWriter::create(fs, undo_journal, kind, &[], &[])
        .map_err(|error| UndoError::Journal(format_io(undo_journal, &error)))?;
    let mut outcome = UndoOutcome {
        restored: 0,
        completed: false,
        kept: pre_kept,
    };

    // Source folders this undo brings back, whatever brought them back, and the ones
    // that stayed and get something back.
    let mut recreated: BTreeSet<PathBuf> = BTreeSet::new();
    let mut refilled: BTreeSet<PathBuf> = BTreeSet::new();
    for action in &actions {
        if writer.failed() {
            // The undo journal is dead: nothing else runs, exactly as a
            // forward operation stops (PLAN §5.4).
            return Err(UndoError::Journal(super::run::JOURNAL_DEAD.to_string()));
        }
        match execute_action(fs, action, &mut writer, now, &mut recreated) {
            Ok(Some(kept_reason)) => outcome.kept.push(ItemOutcome::Kept {
                path: action_path(action),
                reason: kept_reason,
            }),
            Ok(None) => {
                outcome.restored += 1;
                if let UndoAction::MoveBack { source, .. } = action {
                    refilled.extend(source.parent().map(Path::to_path_buf));
                }
            }
            Err(super::run::DeleteSourceError::Journal(what)) => {
                return Err(UndoError::Journal(what));
            }
            Err(super::run::DeleteSourceError::Failed(what)) => {
                outcome.kept.push(ItemOutcome::Kept {
                    path: action_path(action),
                    reason: what,
                });
            }
        }
    }

    let planned_dates = working
        .iter()
        .filter_map(|step| match step {
            Step::RemoveDirIfEmpty { path, times, .. } => Some((path.clone(), *times)),
            _ => None,
        })
        .collect();
    restore_source_folders(
        fs,
        &dir_info,
        &planned_dates,
        recreated,
        refilled,
        &mut writer,
        &mut outcome,
    )?;

    writer
        .flush(fs)
        .map_err(|error| UndoError::Journal(format_io(undo_journal, &error)))?;
    outcome.completed = outcome.kept.is_empty();
    Ok(outcome)
}

const FOLDER_IN_DOUBT: &str = "the journal does not show whether the operation made this folder";

/// What an interrupted run did, or may have done, without a line in its journal.
#[derive(Default)]
struct Unrecorded {
    /// Steps the disk proves were done.
    actions: Vec<UndoAction>,
    /// Entries at names the run was to use, whose origin nothing proves.
    kept: Vec<ItemOutcome>,
    /// Source folders that are gone, with the dates and attributes planning read.
    removed_dirs: Vec<(PathBuf, (super::fs::Times, super::fs::Attrs))>,
}

/// Look at the disk for every step the journal does not account for. After a `Done`
/// line there is nothing to find but a copy that failed: every step that worked had
/// its line written before.
fn find_unrecorded(
    fs: &mut dyn Fs,
    working: &[Step],
    steps: &[ForwardStep],
    kind: super::OpKind,
    done_recorded: bool,
) -> Unrecorded {
    let mut found = Unrecorded::default();
    let mut renamed_to: BTreeSet<&Path> = BTreeSet::new();
    let mut planned_names: BTreeSet<&Path> = BTreeSet::new();
    let mut keep = |path: &Path, reason: &str| {
        found.kept.push(ItemOutcome::Kept {
            path: path.to_path_buf(),
            reason: reason.to_string(),
        });
    };
    for (step, slot) in working.iter().zip(steps) {
        if slot.recorded {
            if let Step::Rename { to, .. } = step {
                renamed_to.insert(to);
                planned_names.insert(to);
            }
            continue;
        }
        match step {
            Step::CopyFile {
                source,
                destination,
                ..
            } => {
                let Ok(info) = fs.stat(destination) else {
                    continue;
                };
                let recorded_identity = slot.destination_identity;
                if recorded_identity.is_none()
                    && done_recorded
                    && info.identity.is_some()
                    && !slot.uncertain
                {
                    // The copy never began, or its line would name the file.
                    continue;
                }
                if info.is_dir() || !matches!(fs.adds_nothing(destination, source), Ok(true)) {
                    // Not something this run wrote, or no longer: a file the owner had
                    // or has worked in. Only a file that began as a copy is worth a line.
                    if slot.uncertain
                        || recorded_identity.is_some() && recorded_identity == info.identity
                    {
                        keep(
                            destination,
                            "this unfinished copy holds something its source does not, or its \
                             source is gone",
                        );
                    }
                    continue;
                }
                let ours = recorded_identity.is_some() && recorded_identity == info.identity;
                match (fs.fingerprint(destination), fs.fingerprint(source)) {
                    (Ok(copy), Ok(original)) if ours && copy == original => {
                        found.actions.push(UndoAction::DeleteCopy {
                            path: destination.clone(),
                            identity: recorded_identity,
                            fingerprint: Some(copy.0),
                            source: Some(source.clone()),
                        });
                    }
                    _ => keep(
                        destination,
                        "this may be an unfinished copy, but the journal does not show who \
                         made it",
                    ),
                }
            }
            Step::Rename {
                from,
                source_identity,
                to,
                ..
            } => {
                // The second half of a case-only rename cannot have run without the
                // first.
                let chained = planned_names.contains(from.as_path());
                planned_names.insert(to);
                if (chained && !renamed_to.contains(from.as_path())) || fs.stat(from).is_ok() {
                    continue;
                }
                let Ok(info) = fs.stat(to) else {
                    continue;
                };
                match (source_identity, info.identity) {
                    (Some(planned), Some(actual)) if *planned == actual => {
                        renamed_to.insert(to);
                        found.actions.push(UndoAction::RenameBack {
                            from: to.clone(),
                            to: from.clone(),
                            identity: Some(actual),
                        });
                    }
                    (Some(_), Some(_)) => {}
                    _ => keep(
                        to,
                        "the old name is gone, but the journal does not show whether this is \
                         the renamed file",
                    ),
                }
            }
            Step::CreateDir { path, .. } => {
                // Planning dates only the folders that were not there.
                let was_new = kind == super::OpKind::NewFolder
                    || working.iter().any(
                        |step| matches!(step, Step::ApplyDirTimes { path: dated, .. } if dated == path),
                    );
                if !done_recorded && was_new && fs.stat(path).is_ok_and(|info| info.is_dir()) {
                    keep(path, FOLDER_IN_DOUBT);
                }
            }
            Step::RemoveDirIfEmpty { path, times, attrs } => {
                if !done_recorded
                    && matches!(fs.stat(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
                {
                    found.removed_dirs.push((path.clone(), (*times, *attrs)));
                }
            }
            Step::ApplyDirTimes { .. } | Step::DeleteSource { .. } => {}
        }
    }
    found
}

/// Bring back the source folders the move removed: the ones no file needed (an
/// empty folder) are created here, and every recreated folder takes its dates and
/// attributes back last, deepest first, because filling a folder changes its date. For
/// the same reason a source folder that never went away gets back the date it had when
/// the move was planned, if something was moved back into it.
fn restore_source_folders(
    fs: &mut dyn Fs,
    dir_info: &BTreeMap<PathBuf, (super::fs::Times, super::fs::Attrs)>,
    planned_dates: &BTreeMap<PathBuf, super::fs::Times>,
    mut recreated: BTreeSet<PathBuf>,
    mut refilled: BTreeSet<PathBuf>,
    writer: &mut JournalWriter,
    outcome: &mut UndoOutcome,
) -> Result<(), UndoError> {
    let mut keep = |path: &Path, reason: String| {
        outcome.kept.push(ItemOutcome::Kept {
            path: path.to_path_buf(),
            reason,
        });
    };
    // Path order puts a parent before what it holds.
    for dir in dir_info.keys() {
        match fs.stat(dir) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                keep(
                    dir,
                    format!("the source folder could not be inspected: {error}"),
                );
                continue;
            }
        }
        if let Err(error) = fs.create_dir(dir) {
            keep(
                dir,
                format!("the source folder could not be recreated: {error}"),
            );
            continue;
        }
        recreated.insert(dir.clone());
        writer
            .write_now(
                fs,
                &Record::FolderCreated {
                    step: 0,
                    path: dir.to_string_lossy().to_string(),
                },
            )
            .map_err(|error| UndoError::Journal(error.to_string()))?;
    }
    refilled.extend(
        recreated
            .iter()
            .filter_map(|dir| dir.parent().map(Path::to_path_buf)),
    );
    for dir in refilled.union(&recreated).collect::<Vec<_>>().iter().rev() {
        let info = if recreated.contains(*dir) {
            dir_info.get(*dir).copied()
        } else {
            // Its attributes are as they are now.
            planned_dates.get(*dir).copied().and_then(|times| {
                let now = fs.stat(dir).ok()?;
                Some((times, now.attrs.only(super::fs::Attrs::KEPT_BY_FOLDERS)))
            })
        };
        if let Some((times, attrs)) = info
            && let Err(error) = fs.set_dir_info(dir, times, attrs)
        {
            keep(
                dir,
                format!("the folder could not take its dates and attributes back: {error}"),
            );
        }
    }
    Ok(())
}

fn action_path(action: &UndoAction) -> PathBuf {
    match action {
        UndoAction::DeleteCopy { path, .. } => path.clone(),
        UndoAction::MoveBack { source, .. } => source.clone(),
        UndoAction::RenameBack { from, .. } => from.clone(),
        UndoAction::RemoveCreatedDir { path } => path.clone(),
    }
}

/// Execute one reversed action. `Ok(Some(reason))` keeps the item with that
/// reason; `Ok(None)` restored it.
fn execute_action(
    fs: &mut dyn Fs,
    action: &UndoAction,
    writer: &mut JournalWriter,
    now: Instant,
    recreated: &mut BTreeSet<PathBuf>,
) -> Result<Option<String>, super::run::DeleteSourceError> {
    match action {
        UndoAction::DeleteCopy {
            path,
            identity,
            fingerprint,
            source,
        } => delete_unchanged_copy(
            fs,
            path,
            *identity,
            fingerprint,
            source.as_deref(),
            writer,
            now,
        ),
        UndoAction::MoveBack {
            copy,
            source,
            identity,
            fingerprint,
        } => move_back(
            fs,
            copy,
            source,
            *identity,
            fingerprint,
            writer,
            now,
            recreated,
        ),
        UndoAction::RenameBack { from, to, identity } => {
            let Ok(info) = fs.stat(from) else {
                return Ok(Some("the entry is gone".to_string()));
            };
            if let (Some(renamed), Some(actual)) = (identity, info.identity)
                && *renamed != actual
            {
                return Ok(Some(
                    "a different file took the renamed one's name".to_string(),
                ));
            }
            match fs.rename_noreplace(from, to) {
                Ok(()) => {
                    writer
                        .write_now(
                            fs,
                            &Record::Renamed {
                                step: 0,
                                from: from.to_string_lossy().to_string(),
                                to: to.to_string_lossy().to_string(),
                            },
                        )
                        .map_err(|error| {
                            super::run::DeleteSourceError::Journal(error.to_string())
                        })?;
                    Ok(None)
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    Ok(Some("the old name is taken again".to_string()))
                }
                Err(error) => Err(super::run::DeleteSourceError::Failed(error.to_string())),
            }
        }
        UndoAction::RemoveCreatedDir { path } => match fs.stat(path) {
            Err(_) => Ok(Some("the folder is gone".to_string())),
            Ok(info) if !info.is_dir() => Ok(Some("a file took the folder's name".to_string())),
            Ok(_) => match fs.remove_dir_if_empty(path) {
                Ok(()) => {
                    writer
                        .write_now(
                            fs,
                            &Record::DirRemoved {
                                step: 0,
                                path: path.to_string_lossy().to_string(),
                                times: Default::default(),
                                attrs: Default::default(),
                            },
                        )
                        .map_err(|error| {
                            super::run::DeleteSourceError::Journal(error.to_string())
                        })?;
                    Ok(None)
                }
                Err(_) => Ok(Some("the folder is not empty".to_string())),
            },
        },
    }
}

/// Delete one copy whose ownership is proven: the recorded identity and the
/// recorded content fingerprint must both match the file on disk.
fn delete_unchanged_copy(
    fs: &mut dyn Fs,
    path: &Path,
    identity: Option<super::fs::FileIdentity>,
    fingerprint: &Option<Vec<u8>>,
    source: Option<&Path>,
    writer: &mut JournalWriter,
    now: Instant,
) -> Result<Option<String>, super::run::DeleteSourceError> {
    let info = match fs.stat(path) {
        Ok(info) => info,
        Err(_) => return Ok(Some("the copy is gone".to_string())),
    };
    if let (Some(recorded), Some(actual)) = (identity, info.identity)
        && recorded != actual
    {
        return Ok(Some("a different file took the copy's name".to_string()));
    }
    if let Some(recorded) = fingerprint
        && let Ok(actual) = fs.fingerprint(path)
        && ContentFingerprint(recorded.clone()) != actual
    {
        return Ok(Some("the copy changed since the operation".to_string()));
    }
    let kept_in = match source {
        None => None,
        Some(source) => {
            let holds_it = fs
                .fingerprint(source)
                .is_ok_and(|actual| fingerprint.as_ref() == Some(&actual.0));
            if !holds_it {
                return Ok(Some(
                    "its source is gone or has changed, so this copy stays".to_string(),
                ));
            }
            Some(super::run::read_copy(fs, source).map_err(super::run::DeleteSourceError::Failed)?)
        }
    };
    let expected = super::run::VerifiedSource {
        identity,
        fingerprint: fingerprint.clone().unwrap_or_default(),
        kept_in,
    };
    super::run::delete_source_verified(fs, path, 0, &expected, None, writer, now)?;
    Ok(None)
}

/// Move one verified copy back to its source: copy it there, flush, confirm
/// the content, then delete the copy through the verified hold. Folders that
/// vanished are recreated on the way.
#[allow(clippy::too_many_arguments)]
fn move_back(
    fs: &mut dyn Fs,
    copy: &Path,
    source: &Path,
    identity: Option<super::fs::FileIdentity>,
    fingerprint: &Option<Vec<u8>>,
    writer: &mut JournalWriter,
    now: Instant,
    recreated: &mut BTreeSet<PathBuf>,
) -> Result<Option<String>, super::run::DeleteSourceError> {
    // The copy must still be ours before anything is written back.
    let copy_info = match fs.stat(copy) {
        Ok(info) => info,
        Err(_) => return Ok(Some("the copy is gone".to_string())),
    };
    if let (Some(recorded), Some(actual)) = (identity, copy_info.identity)
        && recorded != actual
    {
        return Ok(Some("a different file took the copy's name".to_string()));
    }
    if let Some(recorded) = fingerprint
        && let Ok(actual) = fs.fingerprint(copy)
        && ContentFingerprint(recorded.clone()) != actual
    {
        return Ok(Some("the copy changed since the operation".to_string()));
    }
    if fs.stat(source).is_ok() {
        return Ok(Some("the old name is taken again".to_string()));
    }
    // Recreate any vanished source folders ("a source folder is gone:
    // recreate it", §3.8).
    let mut missing = Vec::new();
    let mut ancestor = source.parent();
    while let Some(dir) = ancestor {
        if fs.stat(dir).is_err() {
            missing.push(dir.to_path_buf());
        } else {
            break;
        }
        ancestor = dir.parent();
    }
    for dir in missing.iter().rev() {
        if fs.create_dir(dir).is_err() {
            return Err(super::run::DeleteSourceError::Failed(format!(
                "the source folder {} could not be recreated",
                dir.display()
            )));
        }
        // Its dates and attributes come back once everything is in it.
        recreated.insert(dir.clone());
    }
    match fs.copy_file(copy, source, &mut NoProgress) {
        Ok(()) => {}
        Err(error) => {
            return Err(super::run::DeleteSourceError::Failed(format!(
                "the copy could not be moved back: {error}"
            )));
        }
    }
    if let Err(error) = fs.flush(source) {
        return Err(super::run::DeleteSourceError::Failed(format!(
            "the moved-back file could not be flushed: {error}"
        )));
    }
    // The moved-back file must match what the forward operation verified.
    let expected = fingerprint.clone().unwrap_or_default();
    match fs.fingerprint(source) {
        Ok(actual) if !expected.is_empty() && actual.0 == expected => {}
        Ok(_) if expected.is_empty() => {}
        Ok(_) => {
            return Err(super::run::DeleteSourceError::Failed(
                "the moved-back file does not match the recorded copy".to_string(),
            ));
        }
        Err(error) => {
            return Err(super::run::DeleteSourceError::Failed(format!(
                "the moved-back file could not be read: {error}"
            )));
        }
    }
    if let Err(reason) = super::run::verify_metadata(fs, copy, source) {
        return Err(super::run::DeleteSourceError::Failed(format!(
            "both files are kept: {reason}"
        )));
    }
    // Now the copy at the destination goes away, through the verified hold,
    // proven to be the file the journal recorded.
    let kept_in =
        super::run::read_copy(fs, source).map_err(super::run::DeleteSourceError::Failed)?;
    let expected = super::run::VerifiedSource {
        identity,
        fingerprint: fingerprint.clone().unwrap_or_default(),
        kept_in: Some(kept_in),
    };
    super::run::delete_source_verified(fs, copy, 0, &expected, identity, writer, now)?;
    Ok(None)
}

/// A progress callback that never cancels and never reports (undo moves are
/// small and the journal is written at the boundaries that matter).
struct NoProgress;

impl CopyProgress for NoProgress {
    fn flow(&mut self) -> Flow {
        Flow::Continue
    }
}

fn format_io(path: &Path, error: &io::Error) -> String {
    format!("{}: {error}", path.display())
}
