//! The runner: executes a planned operation step by step against [`Fs`],
//! journalling every transition, and owns the one destructive primitive the
//! whole engine (undo included) shares.
//!
//! # Flush discipline (PLAN §5.4, review §5)
//!
//! The plan is written and flushed before anything runs. Ordinary copy
//! completions are batched (BATCH_LINES / BATCH_MILLIS); every other record is
//! written durably at its own boundary, and no destructive step runs before
//! its `DeleteIntent` line is flushed. A journal write or flush failure fails
//! the writer, and the runner stops at the next boundary — nothing
//! destructive runs on a dead journal.
//!
//! # Execution-time revalidation (review §6)
//!
//! Planning cannot prevent a directory being exchanged for a junction while a
//! conflict dialog is open, so every step re-checks its destination parent
//! against the identity recorded at planning (or, for parents this plan
//! created, against the folder the engine itself made), every step re-checks
//! the source's existence and recorded identity, and every destination is
//! re-checked against the caller's conflict decision at the moment the
//! decision is carried out (PLAN §3.8).
//!
//! # What a verified deletion proves
//!
//! A moved source is deleted only through [`delete_source_verified`], which
//! takes the identity and content fingerprint the copy was VERIFIED against:
//! the hold's identity must still be that file, and the source's content must
//! still match what was verified, or the deletion is refused and the source
//! stays (gates 9 and 10 of the review's acceptance table).
//!
//! # Cancellation
//!
//! [`JobControl::flow`] is checked between steps and at every copy progress
//! report. A cancel mid-file deletes the partial destination, as
//! `COPYFILE2_PROGRESS_CANCEL` does; a cancel on the last callback still
//! counts as a cancel, and the engine stats the destination afterwards
//! instead of assuming: a surviving real-name file is reported as uncertain
//! and kept, never deleted on metadata alone (review §4).
//!
//! # Keep-both retargeting
//!
//! A `KeepBoth` decision renames the destination at execution time. The
//! engine journals a `Retargeted` record with the planned destination as
//! `from` and the actual one as `to`, before anything is written at the
//! fresh name. The step's own record (Copied, FolderCreated, Renamed)
//! carries the actual paths it used. Undo reads the pair back under this
//! convention.
//!
//! # Honest gaps
//!
//! No pause or resume (the in-flight file ends cancelled or failed; PAUSE
//! comes with the real `CopyFile2` adapter), no parallel device budgets
//! (later M3 slice), no replace flow (a `Replace` decision is refused), and
//! the time-based batch flush is inert within one `execute` call because the
//! caller supplies a single `Instant` — the job queue drives time in a later
//! slice. The source is not held during the copy itself; the verified
//! fingerprint comparison at the deletion boundary detects changes in that
//! window, and holding the source across the whole copy is the real
//! adapter's job (review §1's full shape).

use super::fs::{CopyProgress, FileIdentity, Flow, Fs, Times};
use super::journal::{JournalWriter, Record};
use super::plan::{Conflict, ConflictChoice, Decisions, Plan, PlanError, Planner, Request, Step};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The message every journal failure after the first carries: the writer is
/// dead and destructive work has stopped (PLAN §5.4).
pub(super) const JOURNAL_DEAD: &str = "the journal failed; destructive work stopped";

/// How the caller stops a job. Checked between steps and at every copy
/// progress report.
pub trait JobControl {
    fn flow(&mut self) -> Flow {
        Flow::Continue
    }
}

/// A control that never cancels.
pub struct RunAll;

impl JobControl for RunAll {
    fn flow(&mut self) -> Flow {
        Flow::Continue
    }
}

/// One skipped item, with the plain reason the outcome reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

/// One failed item, with the plain reason the outcome reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub path: PathBuf,
    pub reason: String,
}

/// What one run did. `completed` is true only when nothing was skipped,
/// failed, left uncertain or left behind, and nothing was cancelled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub completed: bool,
    pub cancelled: bool,
    pub copied: usize,
    pub renamed: usize,
    pub created_dirs: usize,
    pub deleted_sources: usize,
    pub skipped: Vec<Skipped>,
    pub failed: Vec<Failed>,
    /// Real-name files whose ownership or contents could not be established.
    /// Kept and reported, never deleted on metadata alone (review §4).
    pub uncertain: Vec<PathBuf>,
    /// Sources that planned to move but remain (their verified copies may
    /// exist at the destination).
    pub sources_left: Vec<PathBuf>,
}

/// Why a run stopped without a completed [`Outcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    /// A journal write or flush failed outside the step loop (the journal
    /// could not even be opened or written): nothing ran.
    Journal(String),
    /// The journal died mid-run and destructive work stopped at the next
    /// boundary (PLAN §5.4). The partial outcome carries everything that
    /// happened before the failure — uncertain files, skips, sources left —
    /// so the caller can still report them. No `Done` line was written.
    Stopped(Box<Outcome>),
    /// A conflict decision asked for Replace, which needs the later M3
    /// replace flow; the engine refuses rather than improvise.
    ReplaceUnsupported(PathBuf),
    /// Planning failed before anything was written (execute_request only).
    Plan(String),
}

/// Why one verified source deletion could not complete. Shared with undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteSourceError {
    /// The journal failed before or after the deletion: destructive work
    /// stops (PLAN §5.4). A failure after the deletion still has the flushed
    /// `DeleteIntent` proving it.
    Journal(String),
    /// The source was kept and the item failed, with the reason.
    Failed(String),
}

/// The identity and content a move's copy was verified against: the deletion
/// of that source must prove it is deleting exactly this file (review §6,
/// gate 10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSource {
    pub identity: Option<FileIdentity>,
    pub fingerprint: Vec<u8>,
}

/// The engine: plans and runs operations over one [`Fs`].
pub struct Engine<'a> {
    fs: &'a mut dyn Fs,
}

impl<'a> Engine<'a> {
    pub fn new(fs: &'a mut dyn Fs) -> Self {
        Engine { fs }
    }

    /// Build the plan for one request. Nothing is written.
    pub fn plan(&mut self, request: &Request) -> Result<Plan, PlanError> {
        Planner::new(self.fs).plan(request)
    }

    /// Execute a plan with the caller's decisions, journalling into
    /// `journal_path`.
    pub fn execute(
        &mut self,
        plan: &Plan,
        decisions: &Decisions,
        journal_path: &Path,
        now: Instant,
        control: &mut dyn JobControl,
    ) -> Result<Outcome, RunError> {
        // Working copy of the steps with their original indices: the journal
        // records and the undo reader key on plan step numbers.
        let mut steps: Vec<(usize, Step)> = plan.steps.iter().cloned().enumerate().collect();
        let mut outcome = Outcome::default();
        // Step positions whose paired copy failed or was skipped: their
        // `DeleteSource` must never run.
        let mut dropped_deletions = BTreeSet::new();
        // The source identity and content each move's copy was verified
        // against, keyed by the paired `DeleteSource` position (review §6).
        let mut verified_sources: BTreeMap<usize, VerifiedSource> = BTreeMap::new();
        // Directories this run created, by path: a parent the plan did not
        // know revalidates against the folder the engine itself made.
        let mut created_dirs: BTreeMap<PathBuf, FileIdentity> = BTreeMap::new();
        // Copies whose completion record is in the writer's pending buffer —
        // durable to nobody yet. When a flush fails they become uncertain:
        // the copy exists, but recovery could never prove it ours.
        let mut unflushed_copies: Vec<PathBuf> = Vec::new();

        // The ask is answered before anything runs (PLAN §3.8); conflicts
        // without a decision skip, the safe default.
        for conflict in &plan.conflicts {
            match decisions
                .for_destination(&conflict.destination)
                .unwrap_or(ConflictChoice::Skip)
            {
                ConflictChoice::Replace => {
                    return Err(RunError::ReplaceUnsupported(conflict.destination.clone()));
                }
                ConflictChoice::Skip => prune_skipped(&mut steps, conflict, &mut outcome),
                ConflictChoice::KeepBoth => {}
            }
        }

        let planned: Vec<Step> = steps.iter().map(|(_, step)| step.clone()).collect();
        let mut journal = JournalWriter::create(self.fs, journal_path, plan.kind, &planned)
            .map_err(journal_error)?;

        for position in 0..steps.len() {
            if dropped_deletions.contains(&position) {
                continue;
            }
            if journal.failed() {
                // A journal write or flush failed on an earlier step:
                // nothing destructive runs on a dead journal (PLAN §5.4).
                // Copies whose completion records were still unflushed are
                // uncertain from here on — recovery could never prove them
                // ours — and the partial outcome travels with the error so
                // the caller can report what happened before the failure.
                for path in unflushed_copies.drain(..) {
                    if !outcome.uncertain.contains(&path) {
                        outcome.uncertain.push(path);
                    }
                }
                return Err(RunError::Stopped(Box::new(outcome)));
            }
            if control.flow() == Flow::Cancel {
                journal
                    .write_now(
                        self.fs,
                        &Record::Cancelled {
                            step: steps[position].0,
                        },
                    )
                    .map_err(journal_error)?;
                journal
                    .write_now(self.fs, &Record::Done { completed: false })
                    .map_err(journal_error)?;
                outcome.cancelled = true;
                return Ok(outcome);
            }
            let (index, step) = steps[position].clone();
            match &step {
                Step::CreateDir {
                    path,
                    parent_identity,
                } => self.run_create_dir(
                    index,
                    path,
                    *parent_identity,
                    plan.kind,
                    decisions,
                    &mut steps,
                    position,
                    &mut created_dirs,
                    &mut journal,
                    &mut outcome,
                    now,
                ),
                Step::CopyFile {
                    source,
                    source_identity,
                    destination,
                    parent_identity,
                    verify,
                    ..
                } => self.run_copy_file(
                    index,
                    source,
                    *source_identity,
                    destination,
                    *parent_identity,
                    *verify,
                    decisions,
                    &mut steps,
                    position,
                    &mut dropped_deletions,
                    &created_dirs,
                    &mut verified_sources,
                    &mut unflushed_copies,
                    &mut journal,
                    &mut outcome,
                    now,
                    control,
                ),
                Step::Rename {
                    from,
                    source_identity,
                    to,
                    parent_identity,
                } => self.run_rename(
                    index,
                    from,
                    *source_identity,
                    to,
                    *parent_identity,
                    decisions,
                    &mut steps,
                    position,
                    &created_dirs,
                    &mut journal,
                    &mut outcome,
                ),
                Step::ApplyDirTimes { path, times } => {
                    self.run_apply_dir_times(index, path, *times, &mut journal, &mut outcome, now);
                }
                Step::DeleteSource {
                    source,
                    source_identity,
                } => {
                    // Fail closed: without the verified identity and
                    // fingerprint, nothing proves what this deletion would
                    // consume (review §6).
                    let Some(expected) = verified_sources.remove(&position) else {
                        outcome.failed.push(Failed {
                            path: source.clone(),
                            reason: "its copy was never verified; the source stays".to_string(),
                        });
                        outcome.sources_left.push(source.clone());
                        continue;
                    };
                    match delete_source_verified(
                        self.fs,
                        source,
                        index,
                        &expected,
                        *source_identity,
                        &mut journal,
                        now,
                    ) {
                        Ok(true) => outcome.deleted_sources += 1,
                        Ok(false) => outcome.sources_left.push(source.clone()),
                        Err(DeleteSourceError::Failed(what)) => {
                            outcome.failed.push(Failed {
                                path: source.clone(),
                                reason: what,
                            });
                            outcome.sources_left.push(source.clone());
                        }
                        Err(DeleteSourceError::Journal(what)) => {
                            outcome.failed.push(Failed {
                                path: source.clone(),
                                reason: format!("journal: {what}"),
                            });
                            return Err(RunError::Stopped(Box::new(outcome)));
                        }
                    }
                }
                Step::RemoveDirIfEmpty { path } => {
                    // The directory's own times ride on the record, so undo
                    // can recreate a moved source folder as it was (M4).
                    let times = self.fs.stat(path).map(|info| info.times).ok();
                    let record = Record::DirRemoved {
                        step: index,
                        path: path.to_string_lossy().to_string(),
                        times: times.unwrap_or_default(),
                    };
                    match self.fs.remove_dir_if_empty(path) {
                        Ok(()) => {
                            if let Err(_error) = journal.write_now(self.fs, &record) {
                                // The folder is removed but its record is
                                // lost: the partial outcome travels with the
                                // journal failure (PLAN §5.4).
                                return Err(RunError::Stopped(Box::new(outcome)));
                            }
                            outcome.deleted_sources += 1;
                        }
                        // A child that appeared during the move survives
                        // (PLAN §5.4); the folder is reported as left behind.
                        Err(_) => outcome.sources_left.push(path.clone()),
                    }
                }
            }
            if outcome.cancelled {
                // A cancel arrived mid-copy; the Cancelled record is written,
                // and the run ends here with no Done-but-completed claim.
                if let Err(_error) = journal.write_now(self.fs, &Record::Done { completed: false })
                {
                    return Err(RunError::Stopped(Box::new(outcome)));
                }
                return Ok(outcome);
            }
            if let Err(_error) = journal.flush_if_due(self.fs, now) {
                // The flush failed: every batched completion record is
                // undurable, so those copies turn uncertain. The failure's
                // text was already recorded on the item that hit it; the
                // partial outcome carries everything else.
                for path in unflushed_copies.drain(..) {
                    if !outcome.uncertain.contains(&path) {
                        outcome.uncertain.push(path);
                    }
                }
                return Err(RunError::Stopped(Box::new(outcome)));
            }
            if journal.pending_len() == 0 {
                unflushed_copies.clear();
            }
        }

        outcome.completed = outcome.failed.is_empty()
            && outcome.skipped.is_empty()
            && outcome.uncertain.is_empty()
            && outcome.sources_left.is_empty()
            && !outcome.cancelled;
        if let Err(error) = journal.write_now(
            self.fs,
            &Record::Done {
                completed: outcome.completed,
            },
        ) {
            // The Done line's flush carries the batched completion records;
            // while they sit unflushed they are uncertain — the journal
            // cannot prove them ours. A flush that already pushed them to
            // the device leaves nothing to doubt. The run never wrote a
            // durable Done line, so it is NOT complete however far it got
            // (M1: a caller must never see completed=true here).
            outcome.completed = false;
            if journal.pending_len() > 0 {
                for path in unflushed_copies.drain(..) {
                    if !outcome.uncertain.contains(&path) {
                        outcome.uncertain.push(path);
                    }
                }
            }
            let _ = error;
            return Err(RunError::Stopped(Box::new(outcome)));
        }
        if journal.flush(self.fs).is_err() {
            outcome.completed = false;
            if journal.pending_len() > 0 {
                for path in unflushed_copies.drain(..) {
                    if !outcome.uncertain.contains(&path) {
                        outcome.uncertain.push(path);
                    }
                }
            }
            return Err(RunError::Stopped(Box::new(outcome)));
        }
        Ok(outcome)
    }

    /// Convenience: plan and execute in one call. A planning failure comes
    /// back as [`RunError::Plan`] with the plan error's plain text.
    pub fn execute_request(
        &mut self,
        request: &Request,
        decisions: &Decisions,
        journal_path: &Path,
        now: Instant,
        control: &mut dyn JobControl,
    ) -> Result<Outcome, RunError> {
        let plan = self.plan(request).map_err(plan_error)?;
        self.execute(&plan, decisions, journal_path, now, control)
    }
}

// ---- one step's runner helpers -------------------------------------------------

impl<'a> Engine<'a> {
    /// Revalidate a destination parent (review §6): against the planned
    /// identity, or — for a parent this plan created — against the folder
    /// the engine itself made.
    fn check_dest_parent(
        &mut self,
        parent: Option<&Path>,
        planned: Option<FileIdentity>,
        created_dirs: &BTreeMap<PathBuf, FileIdentity>,
    ) -> Result<(), String> {
        let Some(parent) = parent else {
            return Ok(());
        };
        let info = match self.fs.stat(parent) {
            Ok(info) => info,
            Err(error) => return Err(format!("the destination parent is gone: {error}")),
        };
        if !info.is_dir() {
            return Err("the destination parent is not a folder".to_string());
        }
        let actual = info.identity;
        if let Some(expected) = planned
            && actual.is_some_and(|identity| identity != expected)
        {
            return Err("the destination parent changed during the operation".to_string());
        }
        if planned.is_none() {
            // The plan creates this parent, so either the engine made it (a
            // known identity that must still match) or something is wrong:
            // fail closed rather than write beside an unverified folder.
            match created_dirs.get(parent) {
                Some(made) => {
                    if actual.is_some_and(|identity| identity != *made) {
                        return Err(
                            "the destination parent changed during the operation".to_string()
                        );
                    }
                }
                None => {
                    return Err(
                        "the destination parent this plan was to create is not the engine's own folder"
                            .to_string(),
                    );
                }
            }
        }
        Ok(())
    }

    /// The execution-time conflict decision for a name that turned out to be
    /// taken: skip, refuse, or keep both (which retargets the remaining
    /// steps). `Ok(Some(new_destination))` carries the keep-both name.
    #[allow(clippy::too_many_arguments)]
    fn resolve_taken_destination(
        &mut self,
        destination: &Path,
        decisions: &Decisions,
        steps: &mut [(usize, Step)],
        position: usize,
        journal: &mut JournalWriter,
        step_index: usize,
        outcome: &mut Outcome,
    ) -> Result<Option<PathBuf>, ()> {
        match decisions
            .for_destination(destination)
            .unwrap_or(ConflictChoice::Skip)
        {
            ConflictChoice::Replace => {
                // The plan pre-pass already refuses Replace; reaching this
                // point means the destination appeared mid-run.
                outcome.failed.push(Failed {
                    path: destination.to_path_buf(),
                    reason: "replace needs the M3 replace flow".to_string(),
                });
                Err(())
            }
            ConflictChoice::Skip => {
                outcome.skipped.push(Skipped {
                    path: destination.to_path_buf(),
                    reason: "destination name taken; skipped by decision".to_string(),
                });
                Err(())
            }
            ConflictChoice::KeepBoth => match keep_both_destination(self.fs, destination) {
                Some(new_destination) => {
                    // Journal the retarget under the documented convention
                    // before anything is written at the new name.
                    if let Err(error) = journal.write_now(
                        self.fs,
                        &Record::Retargeted {
                            step: step_index,
                            from: destination.to_string_lossy().to_string(),
                            to: new_destination.to_string_lossy().to_string(),
                        },
                    ) {
                        fail_journal(outcome, destination, error);
                        return Err(());
                    }
                    retarget_remaining(steps, position, destination, &new_destination);
                    // Keep-both is a satisfied decision, not a skip: the item
                    // ran, at the fresh name the caller asked for.
                    Ok(Some(new_destination))
                }
                None => {
                    outcome.failed.push(Failed {
                        path: destination.to_path_buf(),
                        reason: "no free name for keep-both".to_string(),
                    });
                    Err(())
                }
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_create_dir(
        &mut self,
        index: usize,
        path: &Path,
        parent_identity: Option<FileIdentity>,
        kind: super::OpKind,
        decisions: &Decisions,
        steps: &mut [(usize, Step)],
        position: usize,
        created_dirs: &mut BTreeMap<PathBuf, FileIdentity>,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
        now: Instant,
    ) {
        // Revalidate the parent (review §6).
        if let Err(reason) = self.check_dest_parent(path.parent(), parent_identity, created_dirs) {
            outcome.failed.push(Failed {
                path: path.to_path_buf(),
                reason,
            });
            return;
        }
        // A new folder that is asked for by name but taken: the decision
        // applies at the moment it is carried out (PLAN §3.8).
        let mut path = path.to_path_buf();
        if kind == super::OpKind::NewFolder && self.fs.stat(&path).is_ok() {
            match self.resolve_taken_destination(
                &path, decisions, steps, position, journal, index, outcome,
            ) {
                Ok(Some(new_path)) => path = new_path,
                Ok(None) => {}
                Err(()) => return,
            }
        }
        match self.fs.create_dir(&path) {
            Ok(identity) => {
                // The engine remembers its own folders, so children created
                // under them can revalidate their parent later (review §6).
                created_dirs.insert(path.clone(), identity);
                if let Err(error) = journal.append(
                    self.fs,
                    Record::FolderCreated {
                        step: index,
                        path: path.to_string_lossy().to_string(),
                    },
                    now,
                ) {
                    // The directory exists but its record is not durable:
                    // stop destructive work (PLAN §5.4). The failed writer
                    // makes every later boundary fail the same way.
                    outcome.failed.push(Failed {
                        path: path.to_path_buf(),
                        reason: format!("journal: {error}"),
                    });
                } else {
                    outcome.created_dirs += 1;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let existing_is_dir = self
                    .fs
                    .stat(&path)
                    .map(|info| info.is_dir())
                    .unwrap_or(false);
                // A copy or move merging into an existing folder is not a
                // new folder; anything else at the planned name goes through
                // the decision, whatever kind asked for the folder (H2).
                if existing_is_dir && kind != super::OpKind::NewFolder {
                    // Silent merge (PLAN §3.8: folders merge without a
                    // question unless a file and a folder share a name).
                } else {
                    match self.resolve_taken_destination(
                        &path, decisions, steps, position, journal, index, outcome,
                    ) {
                        Ok(Some(new_path)) => {
                            if let Ok(new_identity) = self.fs.create_dir(&new_path) {
                                created_dirs.insert(new_path.clone(), new_identity);
                                if let Err(error) = journal.append(
                                    self.fs,
                                    Record::FolderCreated {
                                        step: index,
                                        path: new_path.to_string_lossy().to_string(),
                                    },
                                    now,
                                ) {
                                    outcome.failed.push(Failed {
                                        path: new_path,
                                        reason: format!("journal: {error}"),
                                    });
                                } else {
                                    outcome.created_dirs += 1;
                                }
                            } else {
                                outcome.failed.push(Failed {
                                    path: new_path,
                                    reason: "the keep-both name was taken during the operation"
                                        .to_string(),
                                });
                            }
                        }
                        Ok(None) => {}
                        Err(()) => {}
                    }
                }
            }
            Err(error) => {
                outcome.failed.push(Failed {
                    path: path.to_path_buf(),
                    reason: error.to_string(),
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_copy_file(
        &mut self,
        index: usize,
        source: &Path,
        source_identity: Option<FileIdentity>,
        destination: &Path,
        parent_identity: Option<FileIdentity>,
        verify: bool,
        decisions: &Decisions,
        steps: &mut [(usize, Step)],
        position: usize,
        dropped_deletions: &mut BTreeSet<usize>,
        created_dirs: &BTreeMap<PathBuf, FileIdentity>,
        verified_sources: &mut BTreeMap<usize, VerifiedSource>,
        unflushed_copies: &mut Vec<PathBuf>,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
        now: Instant,
        control: &mut dyn JobControl,
    ) {
        // Revalidate the destination parent and the source (review §6).
        if let Err(reason) =
            self.check_dest_parent(destination.parent(), parent_identity, created_dirs)
        {
            fail_item(outcome, destination, &reason);
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        let verified_source_identity = match self.fs.stat(source) {
            Err(_) => {
                fail_item(
                    outcome,
                    destination,
                    "the source disappeared since planning",
                );
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
            Ok(info) => {
                if let (Some(planned), Some(actual)) = (source_identity, info.identity)
                    && planned != actual
                {
                    fail_item(outcome, destination, "the source changed since planning");
                    drop_paired_delete(steps, position, dropped_deletions);
                    return;
                }
                info.identity
            }
        };

        // The destination is checked again at the moment the decision is
        // carried out (PLAN §3.8).
        let mut destination = destination.to_path_buf();
        if self.fs.stat(&destination).is_ok() {
            match self.resolve_taken_destination(
                &destination,
                decisions,
                steps,
                position,
                journal,
                index,
                outcome,
            ) {
                Ok(Some(new_destination)) => destination = new_destination,
                Ok(None) => {
                    drop_paired_delete(steps, position, dropped_deletions);
                    return;
                }
                Err(()) => {
                    drop_paired_delete(steps, position, dropped_deletions);
                    return;
                }
            }
        }

        let mut progress = RunProgress::new(control);
        let copy_result = self.fs.copy_file(source, &destination, &mut progress);
        // The destination identity came from the destination handle when the
        // first stream started; it is journalled as soon as the engine can
        // touch the journal again.
        if let Some(identity) = progress.destination_identity
            && let Err(error) = journal.append(
                self.fs,
                Record::DestIdentity {
                    step: index,
                    identity,
                },
                now,
            )
        {
            // The copy call has already run: the destination may hold a
            // complete file whose identity was never journalled. It stays,
            // uncertain and reported, and the paired deletion is dropped.
            if self.fs.stat(&destination).is_ok() {
                outcome.uncertain.push(destination.clone());
                let _ = journal.write_now(
                    self.fs,
                    &Record::UncertainFile {
                        step: index,
                        path: destination.to_string_lossy().to_string(),
                    },
                );
            }
            fail_journal(outcome, &destination, error);
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        match copy_result {
            Ok(()) => {}
            Err(_error) if progress.cancelled_seen => {
                // A cancel, including one that arrived on the last callback:
                // the implementation deleted the partial file, but the engine
                // stats instead of assuming — BEFORE journalling, so a dead
                // journal cannot skip the survivor check (review §4).
                let survivor = self.fs.stat(&destination).is_ok();
                if survivor {
                    outcome.uncertain.push(destination.clone());
                }
                if let Err(error) = journal.write_now(self.fs, &Record::Cancelled { step: index }) {
                    fail_journal(outcome, &destination, error);
                } else if survivor {
                    let _ = journal.write_now(
                        self.fs,
                        &Record::UncertainFile {
                            step: index,
                            path: destination.to_string_lossy().to_string(),
                        },
                    );
                }
                outcome.cancelled = true;
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
            Err(error) => {
                // A plain failure: an incomplete real-name file stays for the
                // owner to see (the owner's 2026-12-20 safety decision).
                if self.fs.stat(&destination).is_ok() {
                    outcome.uncertain.push(destination.clone());
                }
                outcome.failed.push(Failed {
                    path: destination.clone(),
                    reason: error.to_string(),
                });
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
        }

        // The completion record comes first; slice 1 records a fingerprint
        // for every copy so undo can prove ownership (the cost is a known
        // measurement TODO, PLAN §5.4).
        let fingerprint = match self.fs.fingerprint(&destination) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                // The copy is there but cannot be proven ours: it stays,
                // uncertain and reported (review §4), never deleted on
                // metadata alone.
                outcome.uncertain.push(destination.clone());
                let _ = journal.write_now(
                    self.fs,
                    &Record::UncertainFile {
                        step: index,
                        path: destination.to_string_lossy().to_string(),
                    },
                );
                outcome.failed.push(Failed {
                    path: destination.clone(),
                    reason: format!("the copy could not be read back: {error}"),
                });
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
        };
        if let Err(error) = journal.append(
            self.fs,
            Record::Copied {
                step: index,
                size: progress.copied,
                fingerprint: fingerprint.0.clone(),
            },
            now,
        ) {
            // The copy is there but its completion line is not: the file
            // stays, uncertain and reported, never deleted on metadata alone
            // (review §4).
            outcome.uncertain.push(destination.clone());
            let _ = journal.write_now(
                self.fs,
                &Record::UncertainFile {
                    step: index,
                    path: destination.to_string_lossy().to_string(),
                },
            );
            outcome.failed.push(Failed {
                path: destination.clone(),
                reason: format!("journal: {error}"),
            });
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        outcome.copied += 1;
        unflushed_copies.push(destination.clone());

        // A move's copy is flushed and confirmed against the source before
        // anything may delete that source (review §5's order: copy completed
        // → destination flushed and verified → permission recorded). The
        // verified identity and content are carried to the deletion, which
        // must prove it is deleting exactly this file (gate 10).
        if verify {
            if let Err(error) = self.fs.flush(&destination) {
                outcome.failed.push(Failed {
                    path: destination.clone(),
                    reason: format!("the copy could not be flushed: {error}"),
                });
                outcome.sources_left.push(source.to_path_buf());
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
            let source_digest = self.fs.fingerprint(source);
            match source_digest {
                Ok(source_digest) if source_digest == fingerprint => {
                    if let Err(error) =
                        journal.append(self.fs, Record::Verified { step: index }, now)
                    {
                        fail_journal(outcome, &destination, error);
                        return;
                    }
                    if let Some(delete_position) = paired_delete_position(steps, position) {
                        verified_sources.insert(
                            delete_position,
                            VerifiedSource {
                                identity: verified_source_identity,
                                fingerprint: source_digest.0,
                            },
                        );
                    }
                }
                Ok(_) => {
                    outcome.failed.push(Failed {
                        path: destination.clone(),
                        reason: "the copy did not match the source".to_string(),
                    });
                    outcome.sources_left.push(source.to_path_buf());
                    drop_paired_delete(steps, position, dropped_deletions);
                }
                Err(error) => {
                    outcome.failed.push(Failed {
                        path: destination.clone(),
                        reason: format!("the copy could not be confirmed: {error}"),
                    });
                    outcome.sources_left.push(source.to_path_buf());
                    drop_paired_delete(steps, position, dropped_deletions);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_rename(
        &mut self,
        index: usize,
        from: &Path,
        source_identity: Option<FileIdentity>,
        to: &Path,
        parent_identity: Option<FileIdentity>,
        decisions: &Decisions,
        steps: &mut [(usize, Step)],
        position: usize,
        created_dirs: &BTreeMap<PathBuf, FileIdentity>,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
    ) {
        // The shared directory is the rename's destination parent (review §6).
        if let Err(reason) = self.check_dest_parent(to.parent(), parent_identity, created_dirs) {
            fail_item(outcome, to, &reason);
            return;
        }
        match self.fs.stat(from) {
            Err(_) => {
                fail_item(outcome, to, "the source disappeared since planning");
                return;
            }
            Ok(info) => {
                if let (Some(planned), Some(actual)) = (source_identity, info.identity)
                    && planned != actual
                {
                    fail_item(outcome, to, "the source changed since planning");
                    return;
                }
            }
        }
        // The execution-time conflict check; the case-only final rename onto
        // ourselves (the intermediate's target) is not a conflict.
        if let Ok(existing) = self.fs.stat(to) {
            let same_entry = existing
                .identity
                .zip(source_identity)
                .is_some_and(|(existing, planned)| existing == planned);
            if !same_entry {
                match self.resolve_taken_destination(
                    to, decisions, steps, position, journal, index, outcome,
                ) {
                    Ok(Some(new_to)) => {
                        self.run_rename_commit(index, from, &new_to, journal, outcome);
                        return;
                    }
                    Ok(None) => return,
                    Err(()) => return,
                }
            }
        }
        self.run_rename_commit(index, from, to, journal, outcome);
    }

    fn run_rename_commit(
        &mut self,
        index: usize,
        from: &Path,
        to: &Path,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
    ) {
        match self.fs.rename_noreplace(from, to) {
            Ok(()) => {
                if let Err(error) = journal.write_now(
                    self.fs,
                    &Record::Renamed {
                        step: index,
                        from: from.to_string_lossy().to_string(),
                        to: to.to_string_lossy().to_string(),
                    },
                ) {
                    outcome.failed.push(Failed {
                        path: to.to_path_buf(),
                        reason: format!("journal: {error}"),
                    });
                    return;
                }
                outcome.renamed += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                outcome.failed.push(Failed {
                    path: to.to_path_buf(),
                    reason: "the destination name was taken during the operation".to_string(),
                });
            }
            Err(error) => {
                outcome.failed.push(Failed {
                    path: to.to_path_buf(),
                    reason: error.to_string(),
                });
            }
        }
    }

    fn run_apply_dir_times(
        &mut self,
        index: usize,
        path: &Path,
        times: Times,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
        now: Instant,
    ) {
        match self.fs.set_dir_times(path, times) {
            Ok(()) => {
                if let Err(error) =
                    journal.append(self.fs, Record::DirTimesApplied { step: index }, now)
                {
                    outcome.failed.push(Failed {
                        path: path.to_path_buf(),
                        reason: format!("journal: {error}"),
                    });
                }
            }
            Err(error) => {
                outcome.failed.push(Failed {
                    path: path.to_path_buf(),
                    reason: format!("the folder's times could not be applied: {error}"),
                });
            }
        }
    }
}

/// The destructive primitive, shared with undo: hold the source, prove it is
/// still the file that was planned and verified (identity, then content),
/// journal `DeleteIntent` carrying the verified fingerprint (written and
/// flushed), re-fingerprint to prove the held file did not change, delete
/// through the verified hold, and journal `SourceDeleted`. Every failure
/// keeps the source and releases the hold.
///
/// `expected` is what the copy was verified against; the runner supplies it
/// for every move, and undo supplies the journal's recorded values. Without
/// it (nothing was verified) the content read after the stand stands in.
///
/// Returns `Ok(true)` when the source was deleted.
pub(super) fn delete_source_verified(
    fs: &mut dyn Fs,
    source: &Path,
    step: usize,
    expected: &VerifiedSource,
    planned_identity: Option<FileIdentity>,
    journal: &mut JournalWriter,
    _now: Instant,
) -> Result<bool, DeleteSourceError> {
    let hold = match fs.hold(source) {
        Ok(hold) => hold,
        Err(error) => {
            return Err(DeleteSourceError::Failed(format!(
                "the source could not be held: {error}"
            )));
        }
    };
    // The name must still be the file this operation planned to move: a
    // different file that took it in the meantime cannot be deleted through
    // this hold (gate 10).
    if let Some(planned) = planned_identity
        && hold.identity != planned
    {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Failed(
            "the source is no longer the file this operation planned to move".to_string(),
        ));
    }
    if let Some(verified_identity) = expected.identity
        && hold.identity != verified_identity
    {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Failed(
            "the source is no longer the file its copy was verified against".to_string(),
        ));
    }
    let fresh = match fs.fingerprint(source) {
        Ok(fresh) => fresh,
        Err(error) => {
            fs.release_hold(hold);
            return Err(DeleteSourceError::Failed(format!(
                "the source could not be read: {error}"
            )));
        }
    };
    // The content must still be what the verified copy holds: a source that
    // changed after its copy was verified keeps its place (gate 9).
    if expected.fingerprint != fresh.0 {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Failed(
            "the source changed after its copy was verified".to_string(),
        ));
    }
    let journalled_fingerprint = expected.fingerprint.clone();
    // The irreversible boundary: the flushed intent comes first (PLAN §5.4).
    if let Err(error) = journal.write_now(
        fs,
        &Record::DeleteIntent {
            step,
            source: source.to_string_lossy().to_string(),
            identity: hold.identity,
            fingerprint: journalled_fingerprint.clone(),
        },
    ) {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Journal(error.to_string()));
    }
    // The source is checked once more under the hold: nothing between the
    // intent and the removal may change what the intent describes.
    let current = match fs.fingerprint(source) {
        Ok(current) => current,
        Err(error) => {
            fs.release_hold(hold);
            return Err(DeleteSourceError::Failed(format!(
                "the source could not be rechecked: {error}"
            )));
        }
    };
    if current.0 != journalled_fingerprint {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Failed(
            "the source changed during the operation".to_string(),
        ));
    }
    if let Err(error) = fs.remove_via(&hold) {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Failed(format!(
            "the source could not be removed: {error}"
        )));
    }
    // The removal happened; its record must be durable before anything else
    // runs. A failure here still has the flushed intent proving it.
    if let Err(error) = journal.write_now(fs, &Record::SourceDeleted { step }) {
        return Err(DeleteSourceError::Journal(error.to_string()));
    }
    Ok(true)
}

/// The engine's copy progress: counts bytes, captures the destination identity
/// the first stream carries, and delegates the flow decision. It never
/// allocates, formats or journals inside a callback (PLAN §5.4); the engine
/// journals after the copy call returns.
struct RunProgress<'c> {
    control: &'c mut dyn JobControl,
    destination_identity: Option<FileIdentity>,
    copied: u64,
    cancelled_seen: bool,
}

impl<'c> RunProgress<'c> {
    fn new(control: &'c mut dyn JobControl) -> Self {
        RunProgress {
            control,
            destination_identity: None,
            copied: 0,
            cancelled_seen: false,
        }
    }
}

impl CopyProgress for RunProgress<'_> {
    fn destination_identity(&mut self, identity: FileIdentity) {
        self.destination_identity = Some(identity);
    }

    fn progress(&mut self, copied: u64, _total: u64) {
        self.copied = copied;
    }

    fn flow(&mut self) -> Flow {
        let flow = self.control.flow();
        if flow == Flow::Cancel {
            self.cancelled_seen = true;
        }
        flow
    }
}

/// Prune a skipped conflict's subtree: destination-side steps under the
/// conflict's destination, and source-side steps under the conflict's source.
/// Each pruned copy or rename destination becomes one `Skipped` item.
fn prune_skipped(steps: &mut Vec<(usize, Step)>, conflict: &Conflict, outcome: &mut Outcome) {
    let destination_root = conflict.destination.clone();
    let source_root = conflict.source.clone();
    let mut skipped_paths = Vec::new();
    steps.retain(|(_, step)| {
        let destination_side = step.inside(&destination_root);
        let source_side = step
            .source_side_path()
            .is_some_and(|path| path.starts_with(&source_root));
        if (destination_side || source_side)
            && matches!(step, Step::CopyFile { .. } | Step::Rename { .. })
        {
            skipped_paths.push(step.primary_path().to_path_buf());
        }
        !destination_side && !source_side
    });
    for path in skipped_paths {
        outcome.skipped.push(Skipped {
            path,
            reason: "destination name taken; skipped by decision".to_string(),
        });
    }
}

/// The paired `DeleteSource` that follows a copy, if any.
fn paired_delete_position(steps: &[(usize, Step)], position: usize) -> Option<usize> {
    let source = match &steps[position].1 {
        Step::CopyFile { source, .. } => source.clone(),
        _ => return None,
    };
    for (offset, (_, step)) in steps.iter().enumerate().skip(position + 1) {
        match step {
            Step::DeleteSource { .. } if step.primary_path() == source => return Some(offset),
            Step::CopyFile { source: other, .. } if *other != source => return None,
            _ => {}
        }
    }
    None
}

/// Drop the paired `DeleteSource` that follows a failed or skipped copy, so a
/// source whose copy did not complete is never deleted.
fn drop_paired_delete(steps: &[(usize, Step)], position: usize, dropped: &mut BTreeSet<usize>) {
    if let Some(offset) = paired_delete_position(steps, position) {
        dropped.insert(offset);
    }
}

/// Rename a subtree's remaining destination-side paths after a keep-both
/// retarget.
fn retarget_remaining(steps: &mut [(usize, Step)], position: usize, old: &Path, new: &Path) {
    for (_, step) in steps.iter_mut().skip(position) {
        step.retarget(old, new);
    }
}

/// Compute the keep-both destination against the live filesystem
/// ("name (2).ext"; a dotfile's leading dot is not an extension separator).
/// A candidate must not push the name past the component limit (PLAN §5.4).
fn keep_both_destination(fs: &mut dyn Fs, destination: &Path) -> Option<PathBuf> {
    let name = destination.file_name()?.to_str()?;
    let dir = destination.parent()?;
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    };
    for attempt in 2..=super::plan::MAX_SUFFIX_ATTEMPTS {
        let mut candidate = format!("{stem} ({attempt})");
        if let Some(extension) = extension {
            candidate.push('.');
            candidate.push_str(extension);
        }
        if candidate.encode_utf16().count() > super::plan::MAX_NAME_CHARS {
            // This suffix does not fit and longer ones are longer still.
            return None;
        }
        let candidate = dir.join(candidate);
        if fs.stat(&candidate).is_err() {
            return Some(candidate);
        }
    }
    None
}

fn journal_error(error: io::Error) -> RunError {
    RunError::Journal(error.to_string())
}

fn plan_error(error: PlanError) -> RunError {
    RunError::Plan(error.to_string())
}

fn fail_item(outcome: &mut Outcome, path: &Path, reason: &str) {
    outcome.failed.push(Failed {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    });
}

fn fail_journal(outcome: &mut Outcome, path: &Path, error: io::Error) {
    // A journal write or flush failure stops destructive work; the failed
    // item carries the reason, and the failed writer makes every later
    // journal boundary fail the same way.
    outcome.failed.push(Failed {
        path: path.to_path_buf(),
        reason: format!("journal: {error}"),
    });
}
