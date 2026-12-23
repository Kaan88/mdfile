//! Undo: the completed journal is the undo record, run backwards through the
//! same destructive machinery as a forward operation (PLAN §5.4, §3.8).
//!
//! The rules, per the undo table of §3.8:
//!
//! - **Copy** — delete the copies that are still unchanged since we wrote
//!   them. Ownership is proven the way the review demands (§4): the recorded
//!   destination identity and the recorded content fingerprint must both
//!   match; changed or replaced copies are kept and listed. So is a copy whose
//!   original is gone, since it may be the last one. An original counts as there only
//!   when it is a file of its own and either the one that was copied, edited or not, or
//!   one that holds what the copy holds. A link back to the copy, or another file under
//!   the old name, does not.
//! - **Move** — move back. A source the operation did not delete keeps its place, and
//!   its copy goes only while that source is there with the copy's content; sources it
//!   did delete are recreated, including folders that must be rebuilt ("a source
//!   folder is gone: recreate it").
//! - **Rename** — rename back, if it is still the file the plan renamed. An old name
//!   that is taken again is kept and listed (the "ask" of the table is the caller's
//!   next step).
//! - **Replace** — take the new file away by the rule for its copy or move, then bring the
//!   old one back from its backup or the bin. Where the new one stays, so does the old one, and
//!   both are named; see [`super::replace`].
//! - **Delete to the Recycle Bin** — put back exactly the journalled item; see
//!   [`super::recycle`].
//! - **New folder** — delete it if still empty; otherwise kept and listed.
//!
//! An interrupted run may have done more than its journal shows. What the disk proves
//! to be such a step is undone with the rest; what only might be one is kept and
//! listed. The undo is complete only when nothing is kept.
//!
//! Every destructive step the undo takes is journalled into its own undo
//! journal through the same verified-delete primitive the forward engine
//! uses ([`super::run`]'s `delete_source_verified`), so a crash during an
//! undo leaves the same kind of truthful record as any other operation. The undo
//! journal says which journal it undoes and ends with Done; the undone journal gets a
//! line naming it. Neither is ever resumed as the original job: an undo that was cut
//! short is finished by undoing the original again.
//!
//! Source folders a move removed come back too, empty ones included, and take their
//! dates and attributes back after everything is in them.
//!
//! Known gaps, honestly: the 30-day history and the Operations panel are later
//! slices; undoing an undo is not this slice's job — it needs the undo journal to
//! carry its own plan record first. A rename on a volume without file identities is
//! renamed back unchecked.

use super::bin::BinTicket;
use super::fs::{
    Attrs, ContentFingerprint, FileIdentity, FileInfo, Fs, Patience, Reparse, Times, VolumeId,
    folder_info_lost, same_file, same_time,
};
use super::journal::{
    JournalWriter, Record, Standing, hand_over, read_journal, read_journal_checked, standing,
    takeovers,
};
use super::plan::{Loss, Replaced, Step, retarget_from};
use super::recover::Taken;
use super::replace::{OldFile, SwapFacts, Swaps, find_old, hold_temporary, is_gone, volume_of};
use super::run::{DeleteSourceError, RunAll, RunProgress};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Why an undo could not run or could not finish cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoError {
    /// Another process owns the journal: the operation is still running.
    InUse(PathBuf),
    /// The job was gone on with after a crash, and this journal of it, the newer one, says
    /// all that was done.
    ContinuedIn(PathBuf),
    /// This journal was begun to go on with a job and never took over. The one named here
    /// says what was done.
    NeverTookOver(PathBuf),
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
            UndoError::ContinuedIn(path) => {
                write!(f, "the operation was continued in {}", path.display())
            }
            UndoError::NeverTookOver(path) => {
                write!(
                    f,
                    "what the operation did is recorded in {}",
                    path.display()
                )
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
    /// What files that were moved back could not keep.
    pub losses: Vec<Loss>,
    /// Nothing was kept or lost: the tree is as it was before the operation.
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
        identity: Option<FileIdentity>,
        fingerprint: Option<Vec<u8>>,
        /// The file the copy was made from. Once that is gone, the copy is what is left.
        source: PathBuf,
        /// Which file that was, where the plan could say.
        source_identity: Option<FileIdentity>,
        /// The source was to go. It must be there with the copy's content.
        moved: bool,
    },
    /// Move one verified copy back to its source (whose deletion the forward
    /// operation journalled).
    MoveBack {
        copy: PathBuf,
        source: PathBuf,
        identity: Option<FileIdentity>,
        fingerprint: Option<Vec<u8>>,
        /// Whether the operation made the copy. One it only found and accepted stays.
        ours: bool,
    },
    /// Rename back. `identity` is the file the plan renamed, where it had one.
    RenameBack {
        from: PathBuf,
        to: PathBuf,
        identity: Option<FileIdentity>,
    },
    /// Remove a folder the operation created, if still empty.
    RemoveCreatedDir {
        path: PathBuf,
        identity: Option<FileIdentity>,
    },
    /// Remove a copy that never got further than its temporary name.
    ClearTemporary {
        path: PathBuf,
        source: PathBuf,
        volume: Option<VolumeId>,
    },
    /// Take a new file away and bring back the one it replaced.
    Unreplace(Box<Unreplace>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Unreplace {
    /// How the new file goes. `None` when it is not there, or stays for a reason of its own.
    new: Option<UndoAction>,
    old: Replaced,
    backup: PathBuf,
    /// The replacement's step, and what the journal says of it.
    swap: Step,
    facts: SwapFacts,
    /// The step that sent the old file to the bin, with the ticket if there is one.
    sent: Option<(usize, Step, Option<BinTicket>)>,
}

impl Unreplace {
    fn find_old(&self, fs: &mut dyn Fs) -> OldFile {
        let sent = self.sent.as_ref();
        let sent = sent.map(|(_, step, ticket)| (step, ticket.as_ref()));
        find_old(fs, &self.swap, &self.facts, sent)
    }
}

/// What an undo of the same journal that was cut had come to.
#[derive(Default)]
struct EarlierUndo {
    /// There was one and it did not finish. What is gone by now is what it undid.
    cut: bool,
    /// The folders it brought back.
    folders: BTreeSet<PathBuf>,
    /// The files it had begun to bring back.
    files: BTreeSet<FileIdentity>,
    /// What the files it brought back could not keep.
    losses: Vec<Loss>,
}

impl EarlierUndo {
    fn read(fs: &mut dyn Fs, original: &Path) -> Result<EarlierUndo, UndoError> {
        let mut earlier = EarlierUndo::default();
        let taken_over = takeovers(fs, original)
            .map_err(|error| UndoError::Journal(format_io(original, &error)))?;
        for (by, undo) in taken_over {
            if !undo {
                return Err(UndoError::ContinuedIn(by));
            }
            earlier.cut = true;
            // One that never got as far as a journal did nothing either.
            for entry in read_journal(fs, &by).unwrap_or_default() {
                match entry.record {
                    Record::FolderCreated { path, .. } => {
                        earlier.folders.insert(path.into());
                    }
                    Record::DestIdentity { identity, .. } => {
                        earlier.files.insert(identity);
                    }
                    Record::Lost { path, reason } => {
                        let loss = Loss {
                            path: path.into(),
                            reason,
                        };
                        if !earlier.losses.contains(&loss) {
                            earlier.losses.push(loss);
                        }
                    }
                    Record::Done { .. } => earlier.cut = false,
                    _ => {}
                }
            }
        }
        Ok(earlier)
    }
}

/// The forward journal's per-step state, enough to build the inverse.
#[derive(Clone, Default)]
struct ForwardStep {
    planned_source: Option<PathBuf>,
    planned_source_identity: Option<FileIdentity>,
    planned_destination: Option<PathBuf>,
    actual_destination: Option<PathBuf>,
    destination_identity: Option<FileIdentity>,
    fingerprint: Option<Vec<u8>>,
    deleted_source: bool,
    source_path: Option<PathBuf>,
    is_move: bool,
    /// The run only found the copy there and accepted it.
    accepted: bool,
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
    match standing(fs, original_journal, &entries)
        .map_err(|error| UndoError::Journal(format_io(original_journal, &error)))?
    {
        Standing::Counts => {}
        Standing::NeverTookOver(older) => return Err(UndoError::NeverTookOver(older)),
        Standing::PassedOver { by, .. } => return Err(UndoError::NeverTookOver(by)),
    }
    let earlier = EarlierUndo::read(fs, original_journal)?;
    let recycled = entries.first().is_some_and(
        |entry| matches!(&entry.record, Record::Header { kind } if *kind == super::OpKind::Recycle),
    );
    if recycled {
        return super::recycle::undo(fs, original_journal, undo_journal, &entries, now);
    }
    let mut header_kind = None;
    let mut plan_steps: Vec<Step> = Vec::new();
    let mut steps: Vec<ForwardStep> = Vec::new();
    let mut actions: Vec<UndoAction> = Vec::new();
    // Source folders the forward move removed, with the times that rode on
    // their DirRemoved records: move-back recreates them as they were.
    let mut dir_info: BTreeMap<PathBuf, (Times, Attrs)> = Default::default();
    // Items decided against at build time (an uncertain-fate move copy that
    // must stay), reported before any action runs.
    let mut pre_kept: Vec<ItemOutcome> = Vec::new();
    // The plan's steps with the names the run really used, for the steps it did not
    // get to record.
    let mut working: Vec<Step> = Vec::new();
    let mut done_recorded = false;
    let mut taken: BTreeMap<PathBuf, Taken> = BTreeMap::new();
    let mut swaps: BTreeMap<usize, SwapFacts> = BTreeMap::new();
    let mut tickets: BTreeMap<usize, BinTicket> = BTreeMap::new();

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
                        source_identity,
                        destination,
                        verify,
                        ..
                    } = step
                    {
                        steps[index].planned_source_identity = *source_identity;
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
            }
            | Record::Accepted {
                step, fingerprint, ..
            } => {
                if let Some(slot) = steps.get_mut(*step) {
                    slot.accepted = matches!(entry.record, Record::Accepted { .. });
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
                // runner rewrote it in memory, a folder's with everything
                // in it, but the journal's Plan record keeps the planned
                // paths, so the same rewrite is applied here. Steps before
                // this one had already run, at the old name.
                retarget_from(
                    working.iter_mut().skip(*step),
                    Path::new(from),
                    Path::new(to),
                );
                for (slot, step) in steps.iter_mut().zip(&working).skip(*step) {
                    if let Step::CopyFile { destination, .. } = step {
                        slot.actual_destination = Some(destination.clone());
                    }
                }
            }
            Record::Renamed { step, from, to } | Record::Moving { step, from, to }
                if matches!(plan_steps.get(*step), Some(Step::Replace { .. })) =>
            {
                let done = matches!(entry.record, Record::Renamed { .. });
                if let Some(planned) = working.get(*step) {
                    swaps
                        .entry(*step)
                        .or_default()
                        .note(planned, from, to, done);
                }
            }
            Record::Recycled { step, ticket } => {
                tickets.insert(*step, ticket.clone());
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
            Record::FolderCreated {
                step,
                path,
                identity,
            } => {
                actions.push(UndoAction::RemoveCreatedDir {
                    path: PathBuf::from(path),
                    identity: *identity,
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
            Record::NameTaken {
                path,
                identity,
                seen,
            } => {
                let (identity, seen) = (*identity, *seen);
                taken.insert(PathBuf::from(path), Taken { identity, seen });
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

    // What is said of a copy that is to replace a file goes by the name it has now, and the
    // two are taken back together.
    let mut new_files: BTreeMap<usize, usize> = BTreeMap::new();
    for (index, step) in working.clone().iter().enumerate() {
        let Step::Replace { temporary, .. } = step else {
            continue;
        };
        let copy = temporary.as_ref().and_then(|_| index.checked_sub(1));
        let slot = copy.map(|copy| steps[copy].clone()).unwrap_or_default();
        let facts = swaps.entry(index).or_default();
        let made = (slot.destination_identity, slot.fingerprint.as_deref());
        facts.settle(fs, step, made);
        let Some(copy) = copy else {
            continue;
        };
        new_files.insert(copy, index);
        match &facts.placed {
            Some(name) => {
                steps[copy].actual_destination = Some(name.clone());
                if let Step::CopyFile { destination, .. } = &mut working[copy] {
                    *destination = name.clone();
                }
            }
            // What is left of a moved file, when its rename was lost: its source was let go, and
            // it went.
            None if slot.deleted_source
                || slot.source_path.is_some()
                    && matches!(step, Step::Replace { source, .. } if is_gone(fs, source, None)) =>
            {
                steps[copy].deleted_source = true;
            }
            // It goes by itself; see `ClearTemporary`.
            None => {
                steps[copy].recorded = true;
                steps[copy].actual_destination = None;
            }
        }
    }

    let mut found = find_unrecorded(fs, &working, &steps, &taken, kind, done_recorded);
    actions.append(&mut found.actions);
    pre_kept.append(&mut found.kept);
    for (path, info) in found.removed_dirs {
        dir_info.entry(path).or_insert(info);
    }

    // Copy and move steps: one action per completed copy, in forward order.
    let mut new_file_actions: BTreeMap<usize, UndoAction> = BTreeMap::new();
    for (index, slot) in steps.iter().enumerate() {
        let mut push = |action| match new_files.get(&index) {
            Some(swap) => drop(new_file_actions.insert(*swap, action)),
            None => actions.push(action),
        };
        let Some(destination) = slot.actual_destination.clone() else {
            continue;
        };
        if slot.is_move && slot.deleted_source {
            let source = slot.source_path.clone().ok_or_else(|| {
                UndoError::MalformedJournal(
                    "a step deleted a source the plan never named".to_string(),
                )
            })?;
            push(UndoAction::MoveBack {
                copy: destination,
                source,
                identity: slot.destination_identity,
                fingerprint: slot.fingerprint.clone(),
                ours: !slot.accepted,
            });
        } else if slot.accepted {
            if fs.stat(&destination).is_ok() {
                pre_kept.push(ItemOutcome::Kept {
                    path: destination,
                    reason: NOT_SHOWN_TO_BE_OURS.to_string(),
                });
            }
        } else if slot.fingerprint.is_some()
            && let Some(source) = slot.planned_source.clone()
        {
            // A copy that completed (plain copy, verify-move whose source
            // delete never ran, or retargeted copy). For a move whose source
            // deletion is NOT recorded, the source decides: gone or changed, the
            // verified copy is possibly the only surviving data and stays, kept and
            // reported (review §4).
            push(UndoAction::DeleteCopy {
                path: destination,
                identity: slot.destination_identity,
                fingerprint: slot.fingerprint.clone(),
                source,
                source_identity: slot.planned_source_identity,
                moved: slot.is_move,
            });
        }
    }

    let pairs = Swaps::of(working.iter());
    let mut sent_by: BTreeMap<usize, usize> = BTreeMap::new();
    for index in 0..working.len() {
        sent_by.extend(pairs.sent_by(index).map(|swap| (swap, index)));
    }
    for (index, facts) in swaps {
        let step = working[index].clone();
        let Step::Replace {
            source,
            source_identity,
            temporary,
            old,
            backup,
            ..
        } = &step
        else {
            continue;
        };
        let new = match (&facts.placed, temporary) {
            (None, Some(temporary)) => new_file_actions.remove(&index).or_else(|| {
                let gone = is_gone(fs, temporary, volume_of(&step));
                (!gone).then(|| UndoAction::ClearTemporary {
                    path: temporary.clone(),
                    source: source.clone(),
                    volume: volume_of(&step),
                })
            }),
            (None, None) => None,
            (Some(name), None) => Some(UndoAction::RenameBack {
                from: name.clone(),
                to: source.clone(),
                identity: *source_identity,
            }),
            (Some(name), Some(_)) => new_file_actions.remove(&index).or_else(|| {
                // A copy that was made again and cut is found on the disk.
                let is_it = |action: &UndoAction| matches!(action, UndoAction::DeleteCopy { path, .. } if path == name);
                let position = actions.iter().position(is_it)?;
                Some(actions.remove(position))
            }),
        };
        let ticket = sent_by.get(&index).and_then(|sent| tickets.get(sent));
        if new.is_none() && !facts.aside && ticket.is_none() {
            continue;
        }
        actions.push(UndoAction::Unreplace(Box::new(Unreplace {
            new,
            old: old.clone(),
            backup: backup.clone(),
            swap: step.clone(),
            facts,
            sent: sent_by.get(&index).map(|sent| {
                let ticket = tickets.get(sent).cloned();
                (*sent, working[*sent].clone(), ticket)
            }),
        })));
    }

    // Reverse completion order: last thing done is the first thing undone.
    actions.reverse();

    let undoes = Record::Undoes {
        journal: original_journal.to_string_lossy().to_string(),
    };
    // What an undo that was cut has lost already goes along, or finishing it would hide it.
    let mut preface = vec![undoes];
    preface.extend(earlier.losses.iter().map(|loss| Record::Lost {
        path: loss.path.to_string_lossy().to_string(),
        reason: loss.reason.clone(),
    }));
    let mut writer = JournalWriter::create(fs, undo_journal, kind, &preface, &[])
        .map_err(|error| UndoError::Journal(format_io(undo_journal, &error)))?;
    // From here on nobody goes on with the job.
    hand_over(fs, original_journal, undo_journal, true)
        .map_err(|error| UndoError::Journal(format_io(original_journal, &error)))?;
    let mut outcome = UndoOutcome {
        restored: 0,
        losses: earlier.losses.clone(),
        completed: false,
        kept: pre_kept,
    };

    // Source folders this undo brings back, whatever brought them back, and the ones
    // that stayed and get something back.
    let mut recreated: BTreeSet<PathBuf> = earlier.folders.clone();
    let mut refilled: BTreeSet<PathBuf> = BTreeSet::new();
    for action in &actions {
        if writer.failed() {
            // The undo journal is dead: nothing else runs, exactly as a
            // forward operation stops (PLAN §5.4).
            return Err(UndoError::Journal(super::run::JOURNAL_DEAD.to_string()));
        }
        let mut undoing = Undoing {
            fs: &mut *fs,
            writer: &mut writer,
            now,
            earlier: &earlier,
            recreated: &mut recreated,
            refilled: &mut refilled,
            losses: &mut outcome.losses,
            kept: &mut outcome.kept,
        };
        if let UndoAction::Unreplace(item) = action {
            match undoing.unreplace(item) {
                Ok(whole) => outcome.restored += usize::from(whole),
                Err(DeleteSourceError::Failed(reason)) => {
                    let path = item.old.path.clone();
                    outcome.kept.push(ItemOutcome::Kept { path, reason });
                }
                Err(DeleteSourceError::Journal(what)) => return Err(UndoError::Journal(what)),
            }
            continue;
        }
        match undoing.execute(action) {
            Ok(Some(kept_reason)) => outcome.kept.push(ItemOutcome::Kept {
                path: action_path(action),
                reason: kept_reason,
            }),
            Ok(None) => outcome.restored += 1,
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

    outcome.completed = outcome.kept.is_empty() && outcome.losses.is_empty();
    let done = Record::Done {
        completed: outcome.completed,
    };
    writer
        .write_now(fs, &done)
        .map_err(|error| UndoError::Journal(format_io(undo_journal, &error)))?;
    Ok(outcome)
}

const NOT_SHOWN_TO_BE_OURS: &str =
    "the operation found this file there, and nothing shows that it made it";
const FOLDER_IN_DOUBT: &str = "the journal does not show whether the operation made this folder";

/// What an interrupted run did, or may have done, without a line in its journal.
#[derive(Default)]
struct Unrecorded {
    /// Steps the disk proves were done.
    actions: Vec<UndoAction>,
    /// Entries at names the run was to use, whose origin nothing proves.
    kept: Vec<ItemOutcome>,
    /// Source folders that are gone, with the dates and attributes planning read.
    removed_dirs: Vec<(PathBuf, (Times, Attrs))>,
}

/// Look at the disk for every step the journal does not account for. After a `Done`
/// line there is nothing to find but a copy that failed: every step that worked had
/// its line written before.
fn find_unrecorded(
    fs: &mut dyn Fs,
    working: &[Step],
    steps: &[ForwardStep],
    taken: &BTreeMap<PathBuf, Taken>,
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
                source_identity,
                destination,
                ..
            } => {
                let Ok(info) = fs.stat(destination) else {
                    continue;
                };
                let recorded_identity = slot.destination_identity;
                if recorded_identity.is_none()
                    && info.identity.is_some()
                    && taken.get(destination).map(|taken| taken.identity) == Some(info.identity)
                {
                    // The owner's file, there since before the job.
                    continue;
                }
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
                            source: source.clone(),
                            source_identity: *source_identity,
                            moved: true,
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
            // What a replacement did is looked up by itself.
            Step::Replace { .. }
            | Step::ApplyDirTimes { .. }
            | Step::DeleteSource { .. }
            | Step::Recycle { .. } => {}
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
    dir_info: &BTreeMap<PathBuf, (Times, Attrs)>,
    planned_dates: &BTreeMap<PathBuf, Times>,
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
        match recreate(fs, writer, dir) {
            Ok(()) => {
                recreated.insert(dir.clone());
            }
            Err(DeleteSourceError::Failed(reason)) => keep(dir, reason),
            Err(DeleteSourceError::Journal(what)) => return Err(UndoError::Journal(what)),
        }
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
                Some((times, now.attrs.only(Attrs::KEPT_BY_FOLDERS)))
            })
        };
        if let Some((times, attrs)) = info {
            let now = fs
                .set_dir_info(dir, times, attrs)
                .and_then(|()| fs.stat(dir));
            match now {
                Ok(now) => {
                    for reason in folder_info_lost(times, attrs, &now) {
                        note_loss(fs, writer, &mut outcome.losses, dir, reason)
                            .map_err(|error| UndoError::Journal(error.to_string()))?;
                    }
                }
                Err(error) => keep(
                    dir,
                    format!("the folder could not take its dates and attributes back: {error}"),
                ),
            }
        }
    }
    Ok(())
}

/// Report something that did not come back whole, and journal it first.
fn note_loss(
    fs: &mut dyn Fs,
    writer: &mut JournalWriter,
    losses: &mut Vec<Loss>,
    path: &Path,
    reason: String,
) -> io::Result<()> {
    let loss = Loss {
        path: path.to_path_buf(),
        reason,
    };
    if losses.contains(&loss) {
        return Ok(());
    }
    writer.write_now(
        fs,
        &Record::Lost {
            path: path.to_string_lossy().to_string(),
            reason: loss.reason.clone(),
        },
    )?;
    losses.push(loss);
    Ok(())
}

fn action_path(action: &UndoAction) -> PathBuf {
    match action {
        UndoAction::DeleteCopy { path, .. } => path.clone(),
        UndoAction::MoveBack {
            copy, ours: false, ..
        } => copy.clone(),
        UndoAction::MoveBack { source, .. } => source.clone(),
        UndoAction::RenameBack { from, .. } => from.clone(),
        UndoAction::RemoveCreatedDir { path, .. } | UndoAction::ClearTemporary { path, .. } => {
            path.clone()
        }
        UndoAction::Unreplace(item) => item.old.path.clone(),
    }
}

/// Bring back one folder. The journal says so first: an undo that takes over from this one
/// has to know that the folder is owed its dates and attributes.
fn recreate(
    fs: &mut dyn Fs,
    writer: &mut JournalWriter,
    dir: &Path,
) -> Result<(), DeleteSourceError> {
    writer
        .write_now(
            fs,
            &Record::FolderCreated {
                step: 0,
                path: dir.to_string_lossy().to_string(),
                identity: None,
            },
        )
        .map_err(|error| DeleteSourceError::Journal(error.to_string()))?;
    fs.create_dir(dir).map(drop).map_err(|error| {
        DeleteSourceError::Failed(format!(
            "the source folder {} could not be recreated: {error}",
            dir.display()
        ))
    })
}

/// `Ok(Some(reason))` keeps the item with that reason; `Ok(None)` restored it.
type Undone = Result<Option<String>, DeleteSourceError>;

fn keep(reason: &str) -> Undone {
    Ok(Some(reason.to_string()))
}

/// What to say of something an undo does not see. Only what is not found is gone.
fn why_missing(error: &io::Error, what: &str) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        format!("{what} is gone")
    } else {
        format!("{what} could not be looked at: {error}")
    }
}

/// What reversing one item works with.
struct Undoing<'a> {
    fs: &'a mut dyn Fs,
    writer: &'a mut JournalWriter,
    now: Instant,
    earlier: &'a EarlierUndo,
    /// Source folders brought back so far; they get their dates at the end.
    recreated: &'a mut BTreeSet<PathBuf>,
    /// Folders that something went back into.
    refilled: &'a mut BTreeSet<PathBuf>,
    losses: &'a mut Vec<Loss>,
    /// For an action that keeps more than one file.
    kept: &'a mut Vec<ItemOutcome>,
}

impl Undoing<'_> {
    fn execute(&mut self, action: &UndoAction) -> Undone {
        match action {
            UndoAction::DeleteCopy {
                path,
                identity,
                fingerprint,
                source,
                source_identity,
                moved,
            } => self.delete_unchanged_copy(
                path,
                *identity,
                fingerprint,
                (source, *source_identity),
                *moved,
            ),
            UndoAction::MoveBack {
                copy,
                source,
                identity,
                fingerprint,
                ours,
            } => {
                let undone = self.move_back(copy, source, *identity, fingerprint, *ours);
                self.refill(source, undone)
            }
            UndoAction::RenameBack { from, to, identity } => {
                let undone = self.rename_back(from, to, *identity);
                self.refill(to, undone)
            }
            UndoAction::ClearTemporary {
                path,
                source,
                volume,
            } => self.clear_temporary(path, source, *volume),
            UndoAction::Unreplace(item) => self.unreplace(item).map(|_| None),
            UndoAction::RemoveCreatedDir { path, identity } => {
                self.remove_created_dir(path, *identity)
            }
        }
    }

    fn write(&mut self, record: &Record) -> Result<(), DeleteSourceError> {
        self.writer
            .write_now(self.fs, record)
            .map_err(|error| DeleteSourceError::Journal(error.to_string()))
    }

    /// Note that something is back in the folder of `path`, if it is.
    fn refill(&mut self, path: &Path, undone: Undone) -> Undone {
        if let Ok(None) = undone {
            self.refilled.extend(path.parent().map(Path::to_path_buf));
        }
        undone
    }

    /// Remove a copy from its temporary name, where nobody has worked in it and its source
    /// holds everything in it.
    fn clear_temporary(&mut self, path: &Path, source: &Path, volume: Option<VolumeId>) -> Undone {
        let Some(hold) = hold_temporary(self.fs, source, path) else {
            return if is_gone(self.fs, path, volume) {
                Ok(None)
            } else if self.fs.stat(path).is_err() {
                keep("the unfinished copy cannot be looked at, so it stays if it is there")
            } else {
                keep(
                    "this unfinished copy holds something its source does not, or its source is \
                     gone",
                )
            };
        };
        let intent = Record::DeleteIntent {
            step: 0,
            source: path.to_string_lossy().to_string(),
            identity: hold.identity,
            fingerprint: Vec::new(),
        };
        if let Err(error) = self.write(&intent) {
            self.fs.release_hold(hold);
            return Err(error);
        }
        if let Err(error) = self.fs.remove_via(&hold) {
            self.fs.release_hold(hold);
            return Err(DeleteSourceError::Failed(format!(
                "the unfinished copy could not be removed: {error}"
            )));
        }
        self.write(&Record::SourceDeleted { step: 0 })?;
        Ok(None)
    }

    /// Take a replacement back. The new file goes first; while it stays, its place is taken and
    /// the old one stays where it is. `false` when something stays, which is on the list then.
    fn unreplace(&mut self, item: &Unreplace) -> Result<bool, DeleteSourceError> {
        let mut whole = true;
        let place = &item.old.path;
        // An undo before this one may have come this far.
        let Step::Replace { source, .. } = &item.swap else {
            return Ok(whole);
        };
        let back = item.facts.aside
            && matches!(item.find_old(self.fs), OldFile::InPlace)
            && (self.earlier.cut || self.fs.stat(source).is_ok());
        if !back && let Some(new) = &item.new {
            let stays = match self.execute(new) {
                Ok(None) => None,
                Ok(Some(reason)) | Err(DeleteSourceError::Failed(reason)) => Some(reason),
                Err(error) => return Err(error),
            };
            match (stays, new) {
                (None, _) => {}
                // It is in nobody's way.
                (Some(reason), UndoAction::ClearTemporary { path, .. }) => {
                    self.stays(path, reason);
                    whole = false;
                }
                // Someone has taken the new file away already, or this undo has once before. The
                // old one's name is free, so it comes back all the same.
                (Some(reason), _)
                    if matches!(
                        self.fs.stat(item.facts.placed.as_deref().unwrap_or(place)),
                        Err(error) if error.kind() == io::ErrorKind::NotFound
                    ) =>
                {
                    if self.fs.stat(source).is_err() {
                        self.stays(place, reason);
                        whole = false;
                    }
                }
                (Some(reason), _) => {
                    let old = match item.find_old(self.fs) {
                        OldFile::InPlace => String::new(),
                        OldFile::Backup => {
                            let reason = "it was replaced, and the file that has its name stays";
                            self.stays(&item.backup, reason.to_string());
                            format!("; the file it replaced is {}", item.backup.display())
                        }
                        OldFile::InBin(_) => {
                            "; the file it replaced is in the Recycle Bin".to_string()
                        }
                        OldFile::Lost(why) => format!("; the file it replaced is {why}"),
                    };
                    let name = item.facts.placed.clone();
                    self.stays(name.as_deref().unwrap_or(place), format!("{reason}{old}"));
                    return Ok(false);
                }
            }
        }
        match item.find_old(self.fs) {
            OldFile::InPlace => {
                // The bin lists the file as long as its own record of it is there.
                if let Some((index, _, Some(ticket))) = &item.sent {
                    self.put_back(*index, ticket, place)?;
                }
                return Ok(whole);
            }
            OldFile::Lost(why) => {
                self.stays(place, format!("the file that was replaced here is {why}"));
                return Ok(false);
            }
            OldFile::InBin(ticket) => {
                let index = item.sent.as_ref().map_or(0, |(index, ..)| *index);
                if let Some(reason) = self.put_back(index, &ticket, place)? {
                    self.stays(place, reason);
                    return Ok(false);
                }
            }
            OldFile::Backup => {
                let from = item.backup.to_string_lossy().to_string();
                let to = place.to_string_lossy().to_string();
                self.write(&Record::Moving {
                    step: 0,
                    from: from.clone(),
                    to: to.clone(),
                })?;
                let back = self
                    .fs
                    .rename_durably(&item.backup, place, Patience::ForAMoment);
                if let Err(error) = back {
                    let why = match error.kind() {
                        io::ErrorKind::AlreadyExists => "something else has its name now".into(),
                        _ => format!("it could not be given its name back: {error}"),
                    };
                    self.stays(&item.backup, format!("it was replaced, and {why}"));
                    return Ok(false);
                }
                self.write(&Record::Renamed { step: 0, from, to })?;
            }
        }
        // Another hard link of the file leads to the same content, wherever this one is.
        let changed = self
            .fs
            .stat(place)
            .is_ok_and(|info| info.times.modified != item.old.modified);
        if changed {
            let reason = "it is back with changes made after it was replaced".to_string();
            note_loss(self.fs, self.writer, self.losses, place, reason)
                .map_err(|error| DeleteSourceError::Journal(error.to_string()))?;
        }
        Ok(whole)
    }

    /// Bring an old file back from the bin to its own name. The bin works with real paths, and
    /// the ticket has its folder's.
    fn put_back(&mut self, index: usize, ticket: &BinTicket, place: &Path) -> Undone {
        let to = ticket
            .original
            .with_file_name(place.file_name().unwrap_or_default());
        super::recycle::put_back(self.fs, self.writer, index, ticket, &to, self.now)
            .map_err(|error| DeleteSourceError::Journal(error.to_string()))
    }

    fn stays(&mut self, path: &Path, reason: String) {
        self.kept.push(ItemOutcome::Kept {
            path: path.to_path_buf(),
            reason,
        });
    }

    /// Recreate every folder above `path` that has gone since ("a source folder is gone:
    /// recreate it", §3.8). Dates and attributes come back once everything is in them.
    fn recreate_parents(&mut self, path: &Path) -> Result<(), DeleteSourceError> {
        let mut missing = Vec::new();
        for dir in path.ancestors().skip(1) {
            if self.fs.stat(dir).is_ok() {
                break;
            }
            missing.push(dir.to_path_buf());
        }
        for dir in missing.into_iter().rev() {
            recreate(self.fs, self.writer, &dir)?;
            self.recreated.insert(dir);
        }
        Ok(())
    }

    fn rename_back(&mut self, from: &Path, to: &Path, identity: Option<FileIdentity>) -> Undone {
        let looked = self.fs.stat(from);
        let Ok(info) = looked else {
            // An undo that was cut did it, or a power cut took the rename itself back.
            let back =
                identity.is_some() && self.fs.stat(to).is_ok_and(|info| info.identity == identity);
            return if back {
                Ok(None)
            } else {
                Ok(looked.err().map(|error| why_missing(&error, "the entry")))
            };
        };
        if let (Some(renamed), Some(actual)) = (identity, info.identity)
            && renamed != actual
        {
            return keep("a different file took the renamed one's name");
        }
        self.recreate_parents(to)?;
        match self.fs.rename_durably(from, to, Patience::None) {
            Ok(()) => {
                self.write(&Record::Renamed {
                    step: 0,
                    from: from.to_string_lossy().to_string(),
                    to: to.to_string_lossy().to_string(),
                })?;
                Ok(None)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                keep("the old name is taken again")
            }
            Err(error) => Err(DeleteSourceError::Failed(error.to_string())),
        }
    }

    fn remove_created_dir(&mut self, path: &Path, identity: Option<FileIdentity>) -> Undone {
        let info = match self.fs.stat(path) {
            Ok(info) => info,
            Err(_) if self.earlier.cut => return Ok(None),
            Err(error) => return Ok(Some(why_missing(&error, "the folder"))),
        };
        if !info.is_dir() {
            return keep("a file took the folder's name");
        }
        if let (Some(made), Some(actual)) = (identity, info.identity)
            && made != actual
        {
            return keep("a different folder took its name");
        }
        if self.fs.remove_dir_if_empty(path).is_err() {
            return keep("the folder is not empty");
        }
        self.write(&Record::DirRemoved {
            step: 0,
            path: path.to_string_lossy().to_string(),
            times: Default::default(),
            attrs: Default::default(),
        })?;
        Ok(None)
    }

    /// Why the file at `path` is not the unchanged copy the journal describes.
    fn changed_since(
        &mut self,
        path: &Path,
        actual: Option<FileIdentity>,
        recorded: Option<FileIdentity>,
        fingerprint: &Option<Vec<u8>>,
    ) -> Option<&'static str> {
        if let (Some(recorded), Some(actual)) = (recorded, actual)
            && recorded != actual
        {
            return Some("a different file took the copy's name");
        }
        if let Some(recorded) = fingerprint
            && let Ok(actual) = self.fs.fingerprint(path)
            && ContentFingerprint(recorded.clone()) != actual
        {
            return Some("the copy changed since the operation");
        }
        None
    }

    /// Delete one copy whose ownership is proven: the recorded identity and the
    /// recorded content fingerprint must both match the file on disk.
    fn delete_unchanged_copy(
        &mut self,
        path: &Path,
        identity: Option<FileIdentity>,
        fingerprint: &Option<Vec<u8>>,
        (source, source_identity): (&Path, Option<FileIdentity>),
        moved: bool,
    ) -> Undone {
        let info = match self.fs.stat(path) {
            Ok(info) => info,
            Err(_) if self.earlier.cut => return Ok(None),
            Err(error) => return Ok(Some(why_missing(&error, "the copy"))),
        };
        if let Some(reason) = self.changed_since(path, info.identity, identity, fingerprint) {
            return keep(reason);
        }
        let kept_in = if !moved && self.is_the_original(source, source_identity, path, &info) {
            // The owner may have worked in the original since; that is what undoing a copy
            // leaves behind.
            None
        } else {
            // Any other file will do only while it holds the same, held through the deletion.
            let original = super::run::read_copy(self.fs, source);
            let content = self.fs.fingerprint(source);
            let holds_it = content
                .as_ref()
                .is_ok_and(|actual| fingerprint.as_ref() == Some(&actual.0));
            let apart = super::run::stands_apart(self.fs, source, path, info.identity);
            if let (Ok(info), Err(error)) = (&original, &content)
                && apart
                && (source_identity.is_none() || info.identity == source_identity)
            {
                // It may well be as it was. Nothing is said of it that nobody saw.
                return Ok(Some(format!(
                    "the file it was copied from could not be read, so this copy stays: {error}"
                )));
            }
            if !holds_it || !apart {
                return keep(if moved {
                    "its source is gone or has changed, so this copy stays"
                } else {
                    self.why_no_original(source, path, info.identity, holds_it)
                });
            }
            Some(original.map_err(DeleteSourceError::Failed)?)
        };
        let expected = super::run::VerifiedSource {
            identity,
            fingerprint: fingerprint.clone().unwrap_or_default(),
            kept_in,
        };
        super::run::delete_source_verified(
            self.fs,
            path,
            0,
            &expected,
            None,
            self.writer,
            self.now,
        )?;
        Ok(None)
    }

    /// Why nothing at `source`, where the copy at `path` was made from, allows for its
    /// deletion. What stands there may well be the owner's newer version of the file: many
    /// programs save by putting a new one in its place, and nothing tells that from a
    /// stranger. It is not called gone, though.
    fn why_no_original(
        &mut self,
        source: &Path,
        path: &Path,
        copy: Option<FileIdentity>,
        holds_it: bool,
    ) -> &'static str {
        const UNSEEN: &str = "the file it was copied from cannot be looked at, so this copy stays";
        let info = match self.fs.stat(source) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return "the file it was copied from is gone, so this copy stays";
            }
            Err(_) => return UNSEEN,
        };
        match same_file(self.fs, (source, info.identity), (path, copy)) {
            Ok(true) => "the place it was copied from leads back to this copy, so it stays",
            // With the copy's content it is none of these. The look before this one failed.
            Ok(false) if holds_it => UNSEEN,
            Ok(false) => {
                "the file it was copied from was replaced or saved anew, so this copy stays"
            }
            Err(_) => UNSEEN,
        }
    }

    /// Whether the file at `source` is still the one the copy at `path` was made from,
    /// whatever has become of its content. Nothing is, when it is a link or the copy itself
    /// seen through one. Some file systems give the identity of a deleted file to a new
    /// one, so the creation date, which the copy took along, has to agree.
    fn is_the_original(
        &mut self,
        source: &Path,
        planned: Option<FileIdentity>,
        path: &Path,
        copy: &FileInfo,
    ) -> bool {
        let Ok(info) = self.fs.stat(source) else {
            return false;
        };
        !info.is_dir()
            && matches!(info.reparse, None | Some(Reparse::Placeholder))
            && planned.is_some()
            && info.identity == planned
            && same_time(info.times.created, copy.times.created)
            && matches!(
                same_file(self.fs, (source, info.identity), (path, copy.identity)),
                Ok(false)
            )
    }

    /// Move one verified copy back to its source: copy it there, flush, confirm
    /// the content, then delete the copy through the verified hold. Folders that
    /// vanished are recreated on the way.
    fn move_back(
        &mut self,
        copy: &Path,
        source: &Path,
        identity: Option<FileIdentity>,
        fingerprint: &Option<Vec<u8>>,
        ours: bool,
    ) -> Undone {
        let failed = DeleteSourceError::Failed;
        // The copy must still be ours before anything is written back.
        let copy_info = match self.fs.stat(copy) {
            Ok(info) => info,
            Err(error) => {
                let back = self.earlier.cut
                    && self
                        .fs
                        .fingerprint(source)
                        .is_ok_and(|actual| fingerprint.as_ref() == Some(&actual.0));
                return if back {
                    Ok(None)
                } else {
                    Ok(Some(why_missing(&error, "the copy")))
                };
            }
        };
        if let Some(reason) = self.changed_since(copy, copy_info.identity, identity, fingerprint) {
            return keep(reason);
        }
        if let Ok(info) = self.fs.stat(source)
            && !self.remove_unfinished(source, info.identity, copy)
        {
            return keep("the old name is taken again");
        }
        self.recreate_parents(source)?;
        let mut control = RunAll;
        let mut progress = RunProgress::new(&mut control, self.writer, 0, true, self.now);
        let copied = self.fs.copy_file(copy, source, &mut progress);
        let RunProgress {
            journal_error,
            mut lost,
            ..
        } = progress;
        if let Some(error) = journal_error {
            return Err(DeleteSourceError::Journal(error.to_string()));
        }
        copied.map_err(|error| failed(format!("the copy could not be moved back: {error}")))?;
        self.fs.flush(source).map_err(|error| {
            failed(format!("the moved-back file could not be flushed: {error}"))
        })?;
        // The moved-back file must match what the forward operation verified.
        let kept_in = super::run::read_copy(self.fs, source).map_err(failed)?;
        let actual = self
            .fs
            .fingerprint(source)
            .map_err(|error| failed(format!("the moved-back file could not be read: {error}")))?;
        if fingerprint
            .as_ref()
            .is_some_and(|expected| *expected != actual.0)
        {
            return Err(failed(
                "the moved-back file does not match the recorded copy".to_string(),
            ));
        }
        super::run::verify_metadata(self.fs, copy, source)
            .map_err(|reason| failed(format!("both files are kept: {reason}")))?;
        if let Ok(back) = self.fs.stat(source) {
            super::run::note_creation_date(&mut lost, &copy_info, &back);
        }
        for reason in lost {
            note_loss(self.fs, self.writer, self.losses, source, reason)
                .map_err(|error| DeleteSourceError::Journal(error.to_string()))?;
        }
        if !ours {
            return keep(
                "the file is back where it was; this one, which the operation only found here, \
                 stays too",
            );
        }
        // Now the copy at the destination goes away, through the verified hold,
        // proven to be the file the journal recorded.
        let expected = super::run::VerifiedSource {
            identity,
            fingerprint: fingerprint.clone().unwrap_or(actual.0),
            kept_in: Some(kept_in),
        };
        super::run::delete_source_verified(
            self.fs,
            copy,
            0,
            &expected,
            identity,
            self.writer,
            self.now,
        )?;
        Ok(None)
    }

    /// Clear away what an undo that was cut had begun to put back at `source`: its own
    /// file, with nothing in it that the copy does not have.
    fn remove_unfinished(
        &mut self,
        source: &Path,
        identity: Option<FileIdentity>,
        copy: &Path,
    ) -> bool {
        if !identity.is_some_and(|identity| self.earlier.files.contains(&identity)) {
            return false;
        }
        let Ok(hold) = self.fs.hold(source) else {
            return false;
        };
        let ours = hold.identity == identity
            && super::run::stands_apart(self.fs, copy, source, identity)
            && matches!(self.fs.adds_nothing(source, copy), Ok(true));
        if ours && self.fs.remove_via(&hold).is_ok() {
            return true;
        }
        self.fs.release_hold(hold);
        false
    }
}

pub(super) fn format_io(path: &Path, error: &io::Error) -> String {
    format!("{}: {error}", path.display())
}
