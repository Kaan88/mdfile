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
//! stays (gates 9 and 10 of the review's acceptance table). The copy is held through
//! the deletion as well, and must still be the file that was verified: a source goes
//! only while its flushed copy stands. A permission an interrupted run left in its
//! journal is no substitute; resume proves everything again.
//! Verification itself also compares what content cannot show, attributes and the
//! modified date ([`metadata_kept`]): a destination that dropped one keeps the
//! move from finishing instead of losing it quietly.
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
//! A folder found at a planned name while resuming takes the planned dates, although it
//! may be one the owner made since the interruption: its line in the journal is what the
//! crash took. Undo then leaves it and says why.
//!
//! No pause (the in-flight file ends cancelled or failed; PAUSE comes with
//! the real `CopyFile2` adapter), no parallel device budgets
//! (later M3 slice), no replace flow (a `Replace` decision is refused), and
//! the time-based batch flush is inert within one `execute` call because the
//! caller supplies a single `Instant` — the job queue drives time in a later
//! slice. The source is not held during the copy itself; the verified
//! fingerprint comparison at the deletion boundary detects changes in that
//! window, and holding the source across the whole copy is the real
//! adapter's job (review §1's full shape).

use super::fs::{
    Attrs, CopyProgress, FileIdentity, FileInfo, Flow, Fs, Hold, Times, metadata_kept,
};
use super::journal::{JournalWriter, Record};
use super::plan::{
    Conflict, ConflictChoice, Decisions, Loss, Plan, PlanError, Planner, Refusal, Request, Step,
};
use super::recover::{Reconciliation, StepState, StepVerdict};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The message every journal failure after the first carries: the writer is
/// dead and destructive work has stopped (PLAN §5.4).
pub(super) const JOURNAL_DEAD: &str = "the journal failed; destructive work stopped";

/// From this size on, a copy first makes the finished copies' lines durable: a crash
/// minutes into a large file must not leave the small ones before it unrecorded.
const LONG_COPY_BYTES: u64 = 16 * 1024 * 1024;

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

/// What one run did. `completed` is true only when everything asked for was done and
/// arrived whole: nothing refused, skipped, failed, lost, left uncertain or left
/// behind, and nothing cancelled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub completed: bool,
    pub cancelled: bool,
    pub copied: usize,
    pub renamed: usize,
    pub created_dirs: usize,
    pub deleted_sources: usize,
    pub skipped: Vec<Skipped>,
    /// What planning refused, with its reasons. An item another selected folder
    /// already covers is not listed: it was done with that folder.
    pub refused: Vec<Skipped>,
    /// What finished copies could not keep.
    pub losses: Vec<Loss>,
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
    /// Planning or reconstruction failed before anything was written
    /// (execute_request's planning, resume's reconciliation alignment).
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
    /// The file that keeps the content once this one is gone. `None` only for an undo
    /// that takes back a plain copy.
    pub kept_in: Option<VerifiedCopy>,
}

/// The copy a deletion relies on, as it was when its content was verified. The
/// deletion holds it and finds it unchanged, or does not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCopy {
    pub path: PathBuf,
    pub identity: Option<FileIdentity>,
    pub size: u64,
    pub modified: i64,
}

impl VerifiedCopy {
    /// Read right after the content comparison.
    pub(super) fn read(fs: &mut dyn Fs, path: &Path) -> io::Result<VerifiedCopy> {
        let info = fs.stat(path)?;
        Ok(VerifiedCopy {
            path: path.to_path_buf(),
            identity: info.identity,
            size: info.size,
            modified: info.times.modified,
        })
    }

    /// Hold the copy, proven to be the one that was verified.
    fn hold(&self, fs: &mut dyn Fs) -> Result<Hold, String> {
        let hold = fs
            .hold(&self.path)
            .map_err(|error| format!("its copy could not be held: {error}"))?;
        match VerifiedCopy::read(fs, &self.path) {
            Ok(now) if now == *self && hold.identity == self.identity => Ok(hold),
            _ => {
                fs.release_hold(hold);
                Err("its copy is no longer the one that was verified".to_string())
            }
        }
    }
}

/// The engine: plans and runs operations over one [`Fs`].
pub struct Engine<'a> {
    fs: &'a mut dyn Fs,
    /// Set by [`Engine::resume`]: a folder found at a planned name is then most likely
    /// the crashed run's own.
    resuming: bool,
}

impl<'a> Engine<'a> {
    pub fn new(fs: &'a mut dyn Fs) -> Self {
        Engine {
            fs,
            resuming: false,
        }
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
        let mut steps: Vec<(usize, Step)> = plan.steps.iter().cloned().enumerate().collect();
        let mut outcome = Outcome::default();
        // Step positions that must never run: a `DeleteSource` whose paired copy failed
        // or was skipped, and the dates of a folder this run did not make after all.
        let mut dropped_deletions = BTreeSet::new();
        // The source identity and content each move's copy was verified
        // against, keyed by the paired `DeleteSource` position (review §6).
        let mut verified_sources: BTreeMap<usize, VerifiedSource> = BTreeMap::new();
        // Directories this run created, by path: a parent the plan did not
        // know revalidates against the folder the engine itself made.
        let mut created_dirs: BTreeMap<PathBuf, Option<FileIdentity>> = BTreeMap::new();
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

        // The journal carries the steps that will run, and its records, undo and
        // recovery all number them by their place in that list.
        let planned: Vec<Step> = steps.into_iter().map(|(_, step)| step).collect();
        let mut steps: Vec<(usize, Step)> = planned.iter().cloned().enumerate().collect();
        outcome.refused = plan
            .refused
            .iter()
            .filter(|item| !matches!(item.refusal, Refusal::CoveredBySelectedParent { .. }))
            .map(|item| Skipped {
                path: item.path.clone(),
                reason: item.refusal.reason(),
            })
            .collect();
        outcome.losses = plan.losses.clone();
        let mut journal = JournalWriter::create(
            self.fs,
            journal_path,
            plan.kind,
            &left_out_records(&outcome),
            &planned,
        )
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
                if journal.batch_undurable() {
                    report_unflushed(&mut outcome, &mut unflushed_copies);
                }
                return Err(RunError::Stopped(Box::new(outcome)));
            }
            if control.flow() == Flow::Cancel {
                return self.finish_cancelled(
                    steps[position].0,
                    &mut journal,
                    outcome,
                    &mut unflushed_copies,
                );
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
                    &mut dropped_deletions,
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
                Step::ApplyDirTimes { path, times, attrs } => {
                    self.run_apply_dir_times(
                        index,
                        path,
                        *times,
                        *attrs,
                        &mut journal,
                        &mut outcome,
                        now,
                    );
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
                Step::RemoveDirIfEmpty { path, times, attrs } => {
                    if run_remove_dir_if_empty(
                        self.fs,
                        index,
                        path,
                        (*times, *attrs),
                        &mut journal,
                        &mut outcome,
                    )
                    .is_err()
                    {
                        // The folder is removed but its record is lost: the
                        // partial outcome travels with the journal failure
                        // (PLAN §5.4).
                        return Err(RunError::Stopped(Box::new(outcome)));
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
                report_unflushed(&mut outcome, &mut unflushed_copies);
                return Err(RunError::Stopped(Box::new(outcome)));
            }
            if journal.pending_len() == 0 {
                unflushed_copies.clear();
            }
        }

        finish_run(self.fs, &mut journal, outcome, &mut unflushed_copies)
    }

    /// End a run the owner cancelled between two steps.
    fn finish_cancelled(
        &mut self,
        step: usize,
        journal: &mut JournalWriter,
        mut outcome: Outcome,
        unflushed_copies: &mut Vec<PathBuf>,
    ) -> Result<Outcome, RunError> {
        outcome.cancelled = true;
        let written = journal
            .write_now(self.fs, &Record::Cancelled { step })
            .and_then(|()| journal.write_now(self.fs, &Record::Done { completed: false }));
        if written.is_err() {
            // Steps have run: what they did travels with the failure.
            if journal.batch_undurable() {
                report_unflushed(&mut outcome, unflushed_copies);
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

// ---- resuming a crashed job ----------------------------------------------------

/// What resume will do with one planned step, decided from the
/// reconciliation's verdicts before anything runs.
enum ResumeAction {
    /// The crashed journal recorded this step finished: skip it.
    Recorded,
    /// Run the step through the engine's ordinary path.
    Run,
    /// The destination holds mdfile's own incomplete file (its identity
    /// matched the recorded `DestIdentity` at reconciliation). Resume proves
    /// the identity again under a hold, journals the proof, removes the
    /// partial, then runs the ordinary copy path (PLAN §5.4: "copy again
    /// over it — mdfile's own file").
    RunOverOwnPartial { recorded_identity: FileIdentity },
    /// A complete survivor stands at the destination and the caller accepted
    /// it as done. The fresh journal records it (so undo can account for it)
    /// and a move still finishes its source deletion.
    AcceptSurvivor,
    /// A survivor this resume keeps and reports: a foreign file, an
    /// unestablishable one, a changed source, or a survivor the caller
    /// declined. Never deleted on metadata alone (review §4).
    KeepReported {
        path: PathBuf,
        reason: String,
        uncertain: bool,
    },
    /// A source deletion to run once it is proven again from disk, against the copy
    /// that stands now.
    VerifyAndDelete,
    /// The crashed run left this step out by the owner's decision, which stands.
    LeaveOut,
    /// A source deletion this resume keeps and reports.
    KeepSource { reason: String },
    /// A copy the crashed journal recorded done, with the live evidence
    /// re-proven at decision time: resume re-records it into the fresh
    /// journal so the next reconciliation sees why the step counts as done.
    /// `identity` is the live file's, carried over only where the crashed journal
    /// recorded the same one, so undo keeps its ownership proof.
    RecordedCopy {
        size: u64,
        fingerprint: Vec<u8>,
        identity: Option<FileIdentity>,
    },
}

impl<'a> Engine<'a> {
    /// Resume a crashed job from a
    /// [`Reconciliation`](super::recover::Reconciliation) of its journal.
    /// Steps the crashed journal recorded complete stay done; unfinished
    /// steps re-run through the engine's ordinary paths; the reconciliation's
    /// survivor classes follow the reconciliation table (PLAN §5.4) and the
    /// caller's one choice. The work lands in a FRESH journal; the crashed
    /// journal is never written or deleted by resume — it stays as the record
    /// of what happened before (unfinished-journal retention), and
    /// reconciling it again stays honest.
    ///
    /// `accept_survivors` answers the table's "offer to accept it as done"
    /// for complete survivors; declining (or any foreign, uncertain or
    /// changed-source finding) keeps the file and reports it, and the resumed
    /// outcome is then not `completed`.
    ///
    /// Resuming a journal whose `Done` line already stands is a pure
    /// accounting no-op: every step counts as recorded, the fresh journal
    /// re-describes the finished job, and nothing touches the world. A
    /// cancelled job is refused — starting the job again is the way back,
    /// not resume.
    pub fn resume(
        &mut self,
        reconciliation: &Reconciliation,
        journal_path: &Path,
        decisions: &Decisions,
        accept_survivors: bool,
        now: Instant,
        control: &mut dyn JobControl,
    ) -> Result<Outcome, RunError> {
        // The crashed run's OWN steps — every `Retargeted` rewrite applied —
        // at their original indices. Executing the planned names instead
        // would fingerprint and re-record names a keep-both decision may
        // have given to someone else's file; the fresh journal's Plan record
        // keeps the planned names, with the rewrites re-journalled first.
        let mut steps: Vec<(usize, Step)> =
            reconciliation.working.iter().cloned().enumerate().collect();
        if steps.len() != reconciliation.steps.len() {
            return Err(RunError::Plan(
                "the reconciliation does not cover every planned step".to_string(),
            ));
        }
        // The retention rule, enforced rather than assumed: a resume that
        // wrote its fresh journal onto the crashed journal it reconciled
        // would forge a second header and plan into the record of what
        // happened before. The comparison is lexical: callers pass the same
        // form of the path they reconciled (the reconciliation carries it
        // verbatim from its own journal open).
        if journal_path == reconciliation.journal_path {
            return Err(RunError::Journal(
                "resume refuses to write onto the crashed journal it reconciled".to_string(),
            ));
        }
        // A cancelled job ended by the user's decision: resuming it would
        // run steps the user cancelled. Starting the job again is the way
        // back, not resume.
        if reconciliation
            .steps
            .iter()
            .any(|found| found.state == StepState::Cancelled)
        {
            return Err(RunError::Plan(
                "the job was cancelled by request; start it again instead of resuming".to_string(),
            ));
        }
        self.resuming = true;
        let kind = reconciliation.kind;
        let mut outcome = Outcome {
            refused: reconciliation.refused.clone(),
            skipped: reconciliation.skipped.clone(),
            losses: reconciliation.losses.clone(),
            ..Outcome::default()
        };
        // Step positions whose paired copy failed or was kept: their
        // `DeleteSource` must never run.
        let mut dropped_deletions = BTreeSet::new();
        // Move deletions run only with proof from this run: the copy it made or
        // accepted, else one freshly derived from a copy that still matches its source
        // (review §6's chain, resumed).
        let mut verified_sources: BTreeMap<usize, VerifiedSource> = BTreeMap::new();
        // Directories the crashed run recorded creating exist; children
        // revalidate against them the way execute's children do (review §6).
        let mut created_dirs: BTreeMap<PathBuf, Option<FileIdentity>> = BTreeMap::new();
        // Copies whose completion record sits in the writer's pending buffer;
        // a flush failure turns them uncertain, exactly as in execute.
        let mut unflushed_copies: Vec<PathBuf> = Vec::new();

        // Decide every step's action before anything runs. The decisions read
        // only the reconciliation and the live tree's cheapest facts; a step
        // whose paired copy is decided later (deletions) keys off the action
        // already decided for the copy, which always precedes it.
        let mut actions: Vec<ResumeAction> = Vec::with_capacity(steps.len());
        for (position, (_, step)) in steps.iter().enumerate() {
            let found = &reconciliation.steps[position];
            let action = match step {
                _ if matches!(found.verdict, StepVerdict::LeftOut { .. }) => ResumeAction::LeaveOut,
                Step::CreateDir { path, .. } => match (&found.state, &found.verdict) {
                    // Only a journalled `FolderCreated` makes the folder this
                    // job's own work: re-recording one for a folder the plan
                    // merely merged into would let undo remove a folder the
                    // user had before the job. A folder that exists without
                    // its line (the crash ate the record) simply re-runs the
                    // create — `AlreadyExists` merges silently, and the folder is
                    // nobody's to remove.
                    (StepState::Completed, StepVerdict::Completed) => {
                        if found.merged == Some(false) {
                            dropped_deletions.extend(dir_times_position(&steps, path));
                        }
                        // The folder exists; children revalidate against it.
                        match self.fs.stat(path) {
                            Ok(info) => match info.identity {
                                Some(identity) => {
                                    created_dirs.insert(path.clone(), Some(identity));
                                    ResumeAction::Recorded
                                }
                                // The volume cannot answer for identities:
                                // re-run the step and let the ordinary path
                                // report whatever it finds.
                                None => ResumeAction::Run,
                            },
                            // Vanished since reconciliation: create it again.
                            Err(_) => ResumeAction::Run,
                        }
                    }
                    (_, StepVerdict::Uncertain { reason }) => ResumeAction::KeepReported {
                        path: path.clone(),
                        reason: reason.clone(),
                        uncertain: true,
                    },
                    _ => ResumeAction::Run,
                },
                Step::ApplyDirTimes { .. } => match found.verdict {
                    StepVerdict::Completed => ResumeAction::Recorded,
                    _ => ResumeAction::Run,
                },
                Step::CopyFile { destination, .. } => match &found.verdict {
                    StepVerdict::LeftOut { .. } => ResumeAction::LeaveOut,
                    StepVerdict::Completed => {
                        // Re-prove the live content now so the fresh journal can carry
                        // it: the next reconciliation of THIS journal must see why the
                        // step counts as done. It must be the content reconciliation
                        // saw; recording a later edit as mdfile's copy would let undo
                        // delete it.
                        match self
                            .fs
                            .stat(destination)
                            .map(|info| self.fs.fingerprint(destination).map(|fp| (info, fp.0)))
                        {
                            Ok(Ok((info, fingerprint)))
                                if found.proven.as_ref() == Some(&fingerprint) =>
                            {
                                ResumeAction::RecordedCopy {
                                    size: info.size,
                                    fingerprint,
                                    identity: found
                                        .dest_identity
                                        .filter(|recorded| info.identity == Some(*recorded)),
                                }
                            }
                            // Gone since reconciliation: copy it again.
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                ResumeAction::Run
                            }
                            _ => ResumeAction::KeepReported {
                                path: destination.clone(),
                                reason: "the copy changed since it was made; kept as it is"
                                    .to_string(),
                                uncertain: true,
                            },
                        }
                    }
                    StepVerdict::NotStarted => ResumeAction::Run,
                    StepVerdict::OursIncomplete => match found.dest_identity {
                        Some(recorded_identity) => {
                            ResumeAction::RunOverOwnPartial { recorded_identity }
                        }
                        // Fail closed: without the recorded identity there is
                        // nothing to re-prove ownership against.
                        None => ResumeAction::KeepReported {
                            path: destination.clone(),
                            reason: "the partial's ownership record is missing; kept".to_string(),
                            uncertain: true,
                        },
                    },
                    StepVerdict::CompleteSurvivor => {
                        if accept_survivors {
                            ResumeAction::AcceptSurvivor
                        } else {
                            ResumeAction::KeepReported {
                                path: destination.clone(),
                                reason: "a complete survivor was declined by decision; kept"
                                    .to_string(),
                                uncertain: false,
                            }
                        }
                    }
                    StepVerdict::Foreign => ResumeAction::KeepReported {
                        path: destination.clone(),
                        reason: "the destination is another file's now; kept untouched".to_string(),
                        uncertain: false,
                    },
                    StepVerdict::Uncertain { reason } => ResumeAction::KeepReported {
                        path: destination.clone(),
                        reason: reason.clone(),
                        uncertain: true,
                    },
                    StepVerdict::SourceChanged { reason } => ResumeAction::KeepReported {
                        path: destination.clone(),
                        reason: reason.clone(),
                        uncertain: true,
                    },
                    StepVerdict::SourceDeletePending => ResumeAction::KeepReported {
                        path: destination.clone(),
                        reason: "the step's recorded state is a pending deletion; kept".to_string(),
                        uncertain: true,
                    },
                },
                Step::Rename { from, to, .. } => match &found.verdict {
                    StepVerdict::LeftOut { .. } => ResumeAction::LeaveOut,
                    StepVerdict::Completed => ResumeAction::Recorded,
                    StepVerdict::NotStarted => ResumeAction::Run,
                    StepVerdict::CompleteSurvivor => {
                        if accept_survivors {
                            ResumeAction::AcceptSurvivor
                        } else {
                            ResumeAction::KeepReported {
                                path: to.clone(),
                                reason: "a complete survivor was declined by decision; kept"
                                    .to_string(),
                                uncertain: false,
                            }
                        }
                    }
                    StepVerdict::Foreign => ResumeAction::KeepReported {
                        path: to.clone(),
                        reason: "the destination name is another file's now; kept untouched"
                            .to_string(),
                        uncertain: false,
                    },
                    StepVerdict::Uncertain { reason } => ResumeAction::KeepReported {
                        path: to.clone(),
                        reason: reason.clone(),
                        uncertain: true,
                    },
                    StepVerdict::SourceChanged { reason } => ResumeAction::KeepReported {
                        path: from.clone(),
                        reason: reason.clone(),
                        uncertain: true,
                    },
                    // Rename steps carry no deletions; these two cannot arise
                    // from the classifier, and keeping the file is the safe
                    // reading of any that do.
                    StepVerdict::SourceDeletePending | StepVerdict::OursIncomplete => {
                        ResumeAction::KeepReported {
                            path: to.clone(),
                            reason: "the rename's state could not be re-established; kept"
                                .to_string(),
                            uncertain: true,
                        }
                    }
                },
                Step::DeleteSource { source, .. } => {
                    match (&found.state, &found.verdict) {
                        (_, StepVerdict::Completed) | (StepState::Completed, _) => {
                            ResumeAction::Recorded
                        }
                        (_, StepVerdict::SourceChanged { reason }) => ResumeAction::KeepSource {
                            reason: reason.clone(),
                        },
                        // Whether the deletion may run depends on what happens to its
                        // paired copy, decided at an earlier position. A flushed intent
                        // changes nothing: it says what the copy held then, and only
                        // the copy that stands now lets the source go.
                        _ => {
                            let Some(copy_position) = paired_copy_position(&steps, position) else {
                                return Err(RunError::Plan(format!(
                                    "the deletion of {} has no paired copy",
                                    source.display()
                                )));
                            };
                            match &actions[copy_position] {
                                ResumeAction::Run
                                | ResumeAction::RunOverOwnPartial { .. }
                                | ResumeAction::AcceptSurvivor => {
                                    // The copy re-runs or is accepted, and
                                    // re-proves itself; the deletion follows
                                    // on that fresh proof.
                                    ResumeAction::VerifyAndDelete
                                }
                                // The copy is recorded complete: the crash
                                // fell between the verified copy and the
                                // flushed intent, so the proof is re-derived
                                // from disk at the deletion.
                                ResumeAction::Recorded | ResumeAction::RecordedCopy { .. } => {
                                    ResumeAction::VerifyAndDelete
                                }
                                ResumeAction::LeaveOut => ResumeAction::LeaveOut,
                                ResumeAction::KeepReported { .. } => ResumeAction::KeepSource {
                                    reason: "its copy did not resume; the source stays".to_string(),
                                },
                                // Fail closed on a state a copy step can
                                // never carry.
                                ResumeAction::VerifyAndDelete | ResumeAction::KeepSource { .. } => {
                                    ResumeAction::KeepSource {
                                        reason: "its copy did not resume; the source stays"
                                            .to_string(),
                                    }
                                }
                            }
                        }
                    }
                }
                Step::RemoveDirIfEmpty { .. } => match found.verdict {
                    StepVerdict::Completed => ResumeAction::Recorded,
                    _ => ResumeAction::Run,
                },
            };
            actions.push(action);
        }

        // The fresh journal carries the full PLANNED step list so record
        // indices stay index-aligned with what undo reads back; the rewrites
        // are re-journalled first, in journal order, keeping the convention
        // that a `Retargeted` line precedes any record at the fresh name.
        let planned: Vec<Step> = reconciliation.plan.clone();
        let mut journal = JournalWriter::create(
            self.fs,
            journal_path,
            kind,
            &left_out_records(&outcome),
            &planned,
        )
        .map_err(journal_error)?;
        for (step, from, to) in &reconciliation.retargets {
            if let Err(error) = journal.write_now(
                self.fs,
                &Record::Retargeted {
                    step: *step,
                    from: from.clone(),
                    to: to.clone(),
                },
            ) {
                return Err(RunError::Journal(format!("journal: {error}")));
            }
        }

        for position in 0..steps.len() {
            if dropped_deletions.contains(&position) {
                continue;
            }
            if journal.failed() {
                // Same boundary rule as execute: nothing destructive runs on
                // a dead journal, and unflushed completions turn uncertain.
                if journal.batch_undurable() {
                    report_unflushed(&mut outcome, &mut unflushed_copies);
                }
                return Err(RunError::Stopped(Box::new(outcome)));
            }
            if control.flow() == Flow::Cancel {
                return self.finish_cancelled(
                    steps[position].0,
                    &mut journal,
                    outcome,
                    &mut unflushed_copies,
                );
            }
            let (index, step) = steps[position].clone();
            match (&actions[position], &step) {
                // A step the crashed journal recorded done: re-record its
                // completion evidence into the fresh journal, so this
                // journal describes the whole job's state and the next
                // reconciliation (and undo) sees why the step counts as
                // done, not just what this run added.
                (
                    ResumeAction::RecordedCopy {
                        size,
                        fingerprint,
                        identity,
                    },
                    Step::CopyFile { verify, .. },
                ) => {
                    if let Some(identity) = identity
                        && let Err(error) = journal.append(
                            self.fs,
                            Record::DestIdentity {
                                step: index,
                                identity: *identity,
                            },
                            now,
                        )
                    {
                        fail_journal(&mut outcome, step.primary_path(), error);
                    }
                    if let Err(error) = journal.append(
                        self.fs,
                        Record::Copied {
                            step: index,
                            size: *size,
                            fingerprint: fingerprint.clone(),
                        },
                        now,
                    ) {
                        fail_journal(&mut outcome, step.primary_path(), error);
                    } else {
                        // The re-recorded completion sits in the writer's
                        // pending buffer like any copy's: a flush failure
                        // must turn it uncertain in the partial outcome,
                        // exactly as execute's copies do.
                        unflushed_copies.push(step.primary_path().to_path_buf());
                    }
                    // A move's copy counts as done only with its Verified
                    // proof, and the next reconciliation reads this journal
                    // by the same rule the crashed one wrote.
                    if *verify {
                        // The crashed run may have died before the flush its own
                        // `Verified` line followed.
                        if let Err(error) = self.fs.flush(step.primary_path()) {
                            fail_item(
                                &mut outcome,
                                step.primary_path(),
                                &format!("the copy could not be flushed: {error}"),
                            );
                            drop_paired_delete(&steps, position, &mut dropped_deletions);
                        } else if let Err(error) =
                            journal.append(self.fs, Record::Verified { step: index }, now)
                        {
                            fail_journal(&mut outcome, step.primary_path(), error);
                        }
                    }
                }
                (ResumeAction::Recorded, Step::Rename { from, to, .. }) => {
                    if let Err(error) = journal.write_now(
                        self.fs,
                        &Record::Renamed {
                            step: index,
                            from: from.to_string_lossy().to_string(),
                            to: to.to_string_lossy().to_string(),
                        },
                    ) {
                        fail_journal(&mut outcome, to, error);
                    }
                }
                (ResumeAction::LeaveOut, _) => {
                    if let StepVerdict::LeftOut { reason } = &reconciliation.steps[position].verdict
                        && !matches!(step, Step::DeleteSource { .. })
                    {
                        let path = step.primary_path();
                        if let Err(error) = journal.write_now(
                            self.fs,
                            &Record::LeftOut {
                                step: Some(index),
                                path: path.to_string_lossy().to_string(),
                                reason: reason.clone(),
                                by_choice: true,
                            },
                        ) {
                            fail_journal(&mut outcome, path, error);
                        }
                        outcome.skipped.push(Skipped {
                            path: path.to_path_buf(),
                            reason: reason.clone(),
                        });
                    }
                }
                (ResumeAction::Recorded, Step::CreateDir { path, .. }) => {
                    let folder = path.to_string_lossy().to_string();
                    let record = match reconciliation.steps[position].merged {
                        Some(in_doubt) => Record::FolderMerged {
                            step: index,
                            path: folder,
                            in_doubt,
                        },
                        None => Record::FolderCreated {
                            step: index,
                            path: folder,
                        },
                    };
                    if let Err(error) = journal.append(self.fs, record, now) {
                        fail_journal(&mut outcome, path, error);
                    }
                }
                // Copies this resume made or redid moved the folder's date again.
                (ResumeAction::Recorded, Step::ApplyDirTimes { path, times, attrs })
                    if self.fs.stat(path).is_ok_and(|info| {
                        info.times == *times && info.attrs.only(Attrs::KEPT_BY_FOLDERS) == *attrs
                    }) =>
                {
                    if let Err(error) =
                        journal.append(self.fs, Record::DirTimesApplied { step: index }, now)
                    {
                        fail_journal(&mut outcome, step.primary_path(), error);
                    }
                }
                (ResumeAction::Recorded, Step::RemoveDirIfEmpty { path, times, attrs }) => {
                    // The folder is gone. Its planned dates and attributes are
                    // recorded again so undo of THIS journal can recreate it as it
                    // was, also when the crash took the crashed run's own line.
                    if let Err(error) = journal.append(
                        self.fs,
                        Record::DirRemoved {
                            step: index,
                            path: path.to_string_lossy().to_string(),
                            times: *times,
                            attrs: *attrs,
                        },
                        now,
                    ) {
                        fail_journal(&mut outcome, path, error);
                    }
                }
                (ResumeAction::Recorded, Step::DeleteSource { source, .. }) => {
                    // The intent and its proof: without them the next
                    // reconciliation sees a gone source and no permission,
                    // and asks.
                    if let Some(intent) = reconciliation.delete_intents.get(&index)
                        && let Err(error) = journal.write_now(
                            self.fs,
                            &Record::DeleteIntent {
                                step: index,
                                source: intent.source.to_string_lossy().to_string(),
                                identity: intent.identity,
                                fingerprint: intent.fingerprint.clone(),
                            },
                        )
                    {
                        fail_journal(&mut outcome, source, error);
                    }
                    if let Err(error) =
                        journal.write_now(self.fs, &Record::SourceDeleted { step: index })
                    {
                        fail_journal(&mut outcome, source, error);
                    }
                }
                (
                    ResumeAction::KeepReported {
                        path,
                        reason,
                        uncertain,
                    },
                    _,
                ) => {
                    // An entry is listed among the uncertain files only
                    // while it still exists: a kept ask about a file that
                    // is not there is a skipped item, not a surviving one.
                    let stands = self.fs.stat(path).is_ok();
                    if *uncertain && stands && !outcome.uncertain.contains(path) {
                        outcome.uncertain.push(path.clone());
                    }
                    // An undo of this journal has to name it too, unless it is plainly
                    // someone else's.
                    let foreign = reconciliation.steps[position].verdict == StepVerdict::Foreign;
                    if stands
                        && !foreign
                        && let Err(error) = journal.write_now(
                            self.fs,
                            &Record::UncertainFile {
                                step: index,
                                path: path.to_string_lossy().to_string(),
                            },
                        )
                    {
                        fail_journal(&mut outcome, path, error);
                    }
                    outcome.skipped.push(Skipped {
                        path: path.clone(),
                        reason: reason.clone(),
                    });
                }
                (ResumeAction::KeepSource { reason }, _) => {
                    outcome.failed.push(Failed {
                        path: step.primary_path().to_path_buf(),
                        reason: reason.clone(),
                    });
                    outcome.sources_left.push(step.primary_path().to_path_buf());
                }
                (
                    _,
                    Step::CreateDir {
                        path,
                        parent_identity,
                    },
                ) => {
                    self.run_create_dir(
                        index,
                        path,
                        *parent_identity,
                        kind,
                        decisions,
                        &mut steps,
                        position,
                        &mut dropped_deletions,
                        &mut created_dirs,
                        &mut journal,
                        &mut outcome,
                        now,
                    );
                }
                (
                    ResumeAction::RunOverOwnPartial { recorded_identity },
                    Step::CopyFile {
                        source,
                        source_identity,
                        destination,
                        parent_identity,
                        verify,
                        ..
                    },
                ) => {
                    // Redoing needs the source: check it BEFORE destroying
                    // the partial, so a changed world cannot leave less than
                    // the crash did (gates 9 and 10).
                    let source_ready = match self.fs.stat(source) {
                        Err(_) => {
                            fail_item(
                                &mut outcome,
                                destination,
                                "the source disappeared since planning",
                            );
                            false
                        }
                        Ok(info) => {
                            let changed = matches!(
                                (*source_identity, info.identity),
                                (Some(planned), Some(actual)) if planned != actual
                            );
                            if changed {
                                fail_item(
                                    &mut outcome,
                                    destination,
                                    "the source changed since planning",
                                );
                            }
                            !changed
                        }
                    };
                    if !source_ready {
                        drop_paired_delete(&steps, position, &mut dropped_deletions);
                        continue;
                    }
                    match self.remove_own_partial(
                        source,
                        destination,
                        *recorded_identity,
                        index,
                        &mut journal,
                        &mut outcome,
                    ) {
                        Ok(()) => self.run_copy_file(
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
                        Err(()) => {
                            drop_paired_delete(&steps, position, &mut dropped_deletions);
                        }
                    }
                }
                (
                    ResumeAction::AcceptSurvivor,
                    Step::CopyFile {
                        source,
                        source_identity,
                        destination,
                        verify,
                        ..
                    },
                ) => {
                    self.accept_survivor_copy(
                        index,
                        source,
                        *source_identity,
                        destination,
                        reconciliation.steps[position].proven.as_deref(),
                        *verify,
                        &steps,
                        position,
                        &mut dropped_deletions,
                        &mut verified_sources,
                        &mut journal,
                        &mut outcome,
                    );
                }
                (
                    ResumeAction::AcceptSurvivor,
                    Step::Rename {
                        from,
                        source_identity,
                        to,
                        ..
                    },
                ) => {
                    self.accept_survivor_rename(
                        index,
                        from,
                        *source_identity,
                        to,
                        &mut journal,
                        &mut outcome,
                    );
                }
                (
                    _,
                    Step::CopyFile {
                        source,
                        source_identity,
                        destination,
                        parent_identity,
                        verify,
                        ..
                    },
                ) => {
                    self.run_copy_file(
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
                    );
                }
                (
                    _,
                    Step::Rename {
                        from,
                        source_identity,
                        to,
                        parent_identity,
                    },
                ) => {
                    self.run_rename(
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
                    );
                }
                (_, Step::ApplyDirTimes { path, times, attrs }) => {
                    self.run_apply_dir_times(
                        index,
                        path,
                        *times,
                        *attrs,
                        &mut journal,
                        &mut outcome,
                        now,
                    );
                }
                (
                    _,
                    Step::DeleteSource {
                        source,
                        source_identity,
                    },
                ) => {
                    let expected = match verified_sources.remove(&position) {
                        Some(expected) => expected,
                        None => {
                            // The deletion is proven freshly, against the copy that
                            // stands (gates 9 and 10), or it does not happen — fail
                            // closed, without proof nothing here may be deleted
                            // (review §6).
                            let destination =
                                paired_copy_position(&steps, position).and_then(|copy_position| {
                                    match &steps[copy_position].1 {
                                        Step::CopyFile { destination, .. } => {
                                            Some(destination.clone())
                                        }
                                        _ => None,
                                    }
                                });
                            match self.derive_deletion_proof(
                                source,
                                *source_identity,
                                destination.as_deref(),
                                &mut outcome,
                            ) {
                                Some(proof) => proof,
                                None => {
                                    outcome.sources_left.push(source.clone());
                                    continue;
                                }
                            }
                        }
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
                (_, Step::RemoveDirIfEmpty { path, times, attrs }) => {
                    if run_remove_dir_if_empty(
                        self.fs,
                        index,
                        path,
                        (*times, *attrs),
                        &mut journal,
                        &mut outcome,
                    )
                    .is_err()
                    {
                        return Err(RunError::Stopped(Box::new(outcome)));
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
                // undurable, so those copies turn uncertain.
                report_unflushed(&mut outcome, &mut unflushed_copies);
                return Err(RunError::Stopped(Box::new(outcome)));
            }
            if journal.pending_len() == 0 {
                unflushed_copies.clear();
            }
        }
        finish_run(self.fs, &mut journal, outcome, &mut unflushed_copies)
    }

    /// Prove the destination is still mdfile's own partial (identity under a
    /// hold), journal that proof durably, and remove the partial so the
    /// ordinary copy path can run against the freed name (PLAN §5.4: "copy
    /// again over it"). The proof line is the fresh journal's record of WHY a
    /// file the crashed run was writing was allowed to be removed; the copy
    /// that follows journals its own destination identity, and readers
    /// folding records in order land on the final one.
    fn remove_own_partial(
        &mut self,
        source: &Path,
        destination: &Path,
        recorded_identity: FileIdentity,
        step: usize,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
    ) -> Result<(), ()> {
        let hold = match self.fs.hold(destination) {
            Ok(hold) => hold,
            Err(error) => {
                fail_item(
                    outcome,
                    destination,
                    &format!("the partial copy could not be held: {error}"),
                );
                return Err(());
            }
        };
        if hold.identity != Some(recorded_identity) {
            // Someone else's file stands there now: never removed.
            self.fs.release_hold(hold);
            outcome.skipped.push(Skipped {
                path: destination.to_path_buf(),
                reason: "the destination is no longer mdfile's partial; kept untouched".to_string(),
            });
            return Err(());
        }
        // Looked at again under the hold, where nobody can write to it: someone may
        // have worked in the file since reconciliation.
        if !matches!(self.fs.adds_nothing(destination, source), Ok(true)) {
            self.fs.release_hold(hold);
            self.journal_uncertain(step, destination, journal, outcome);
            outcome.skipped.push(Skipped {
                path: destination.to_path_buf(),
                reason: "the unfinished copy holds something its source does not; kept as it is"
                    .to_string(),
            });
            return Err(());
        }
        // The durable proof, flushed before the removal (PLAN §5.4).
        if let Err(error) = journal.write_now(
            self.fs,
            &Record::DestIdentity {
                step,
                identity: recorded_identity,
            },
        ) {
            self.fs.release_hold(hold);
            fail_journal(outcome, destination, error);
            return Err(());
        }
        if let Err(error) = self.fs.remove_via(&hold) {
            self.fs.release_hold(hold);
            fail_item(
                outcome,
                destination,
                &format!("the partial copy could not be removed: {error}"),
            );
            return Err(());
        }
        Ok(())
    }

    /// Report a file that stays because its origin is in doubt, and journal it, so that
    /// an undo names it too.
    fn journal_uncertain(
        &mut self,
        step: usize,
        path: &Path,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
    ) {
        outcome.uncertain.push(path.to_path_buf());
        if let Err(error) = journal.write_now(
            self.fs,
            &Record::UncertainFile {
                step,
                path: path.to_string_lossy().to_string(),
            },
        ) {
            fail_journal(outcome, path, error);
        }
    }

    /// Record an accepted complete survivor: the destination's content
    /// matched the source at reconciliation, so the fresh journal carries the
    /// copy as done — with the fingerprint undo uses to prove ownership —
    /// and a move re-proves its source before finishing the deletion.
    #[allow(clippy::too_many_arguments)]
    fn accept_survivor_copy(
        &mut self,
        index: usize,
        source: &Path,
        planned_source_identity: Option<FileIdentity>,
        destination: &Path,
        proven: Option<&[u8]>,
        verify: bool,
        steps: &[(usize, Step)],
        position: usize,
        dropped_deletions: &mut BTreeSet<usize>,
        verified_sources: &mut BTreeMap<usize, VerifiedSource>,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
    ) {
        // The copy may stand only in memory: it reaches the disk before anything calls
        // it verified.
        if verify && let Err(error) = self.fs.flush(destination) {
            outcome.failed.push(Failed {
                path: destination.to_path_buf(),
                reason: format!("the survivor could not be flushed: {error}"),
            });
            outcome.sources_left.push(source.to_path_buf());
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        // The world can move between reconciliation and resume: the survivor
        // must still stand there, or nothing is accepted.
        let Ok(info) = self.fs.stat(destination) else {
            outcome.failed.push(Failed {
                path: destination.to_path_buf(),
                reason: "the survivor disappeared since reconciliation".to_string(),
            });
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        };
        let fingerprint = match self.fs.fingerprint(destination) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                outcome.failed.push(Failed {
                    path: destination.to_path_buf(),
                    reason: format!("the survivor could not be read back: {error}"),
                });
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
        };
        if proven != Some(fingerprint.0.as_slice()) {
            self.journal_uncertain(index, destination, journal, outcome);
            outcome.failed.push(Failed {
                path: destination.to_path_buf(),
                reason: "the survivor changed since it was offered; kept as it is".to_string(),
            });
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        // A survivor whose source can still answer must still match it:
        // re-check BEFORE the fresh journal records the acceptance, so a
        // declined survivor is never described as the job's output.
        if !verify
            && self.fs.stat(source).is_ok()
            && let (Ok(source_fp), Ok(dest_fp)) = (
                self.fs.fingerprint(source),
                self.fs.fingerprint(destination),
            )
            && source_fp != dest_fp
        {
            outcome.failed.push(Failed {
                path: destination.to_path_buf(),
                reason: "the survivor no longer matches its source".to_string(),
            });
            return;
        }
        // The identity undo and a later recovery prove ownership against, read
        // from the file whose content was just matched.
        let identity_line = match info.identity {
            Some(identity) => journal.write_now(
                self.fs,
                &Record::DestIdentity {
                    step: index,
                    identity,
                },
            ),
            None => Ok(()),
        };
        if let Err(error) = identity_line.and_then(|()| {
            journal.write_now(
                self.fs,
                &Record::Copied {
                    step: index,
                    size: info.size,
                    fingerprint: fingerprint.0.clone(),
                },
            )
        }) {
            fail_journal(outcome, destination, error);
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        // Tallies count bytes THIS run moved; an accepted survivor was
        // copied by nobody here, only accounted for.
        if !verify {
            return;
        }
        // A move's survivor finishes like a verified copy: the source must
        // still hold exactly the content the destination proves, or both
        // stay and the step fails (gates 9 and 10).
        let source_info = match self.fs.stat(source) {
            Ok(info) => info,
            Err(_) => {
                outcome.failed.push(Failed {
                    path: source.to_path_buf(),
                    reason: "the source disappeared since planning".to_string(),
                });
                outcome.sources_left.push(source.to_path_buf());
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
        };
        if let (Some(planned), Some(actual)) = (planned_source_identity, source_info.identity)
            && planned != actual
        {
            outcome.failed.push(Failed {
                path: source.to_path_buf(),
                reason: "the source changed since planning".to_string(),
            });
            outcome.sources_left.push(source.to_path_buf());
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        let source_digest = match self.fs.fingerprint(source) {
            Ok(digest) => digest,
            Err(error) => {
                outcome.failed.push(Failed {
                    path: source.to_path_buf(),
                    reason: format!("the source could not be read: {error}"),
                });
                outcome.sources_left.push(source.to_path_buf());
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
        };
        if source_digest != fingerprint {
            outcome.failed.push(Failed {
                path: source.to_path_buf(),
                reason: "the survivor no longer matches its source".to_string(),
            });
            outcome.sources_left.push(source.to_path_buf());
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        let copy = match self
            .metadata_landed(source, destination)
            .and_then(|()| read_copy(self.fs, destination))
        {
            Ok(copy) => copy,
            Err(reason) => {
                outcome.failed.push(Failed {
                    path: source.to_path_buf(),
                    reason,
                });
                outcome.sources_left.push(source.to_path_buf());
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
        };
        if let Err(error) = journal.write_now(self.fs, &Record::Verified { step: index }) {
            fail_journal(outcome, destination, error);
            drop_paired_delete(steps, position, dropped_deletions);
            return;
        }
        if let Some(delete_position) = paired_delete_position(steps, position) {
            verified_sources.insert(
                delete_position,
                VerifiedSource {
                    identity: source_info.identity,
                    fingerprint: source_digest.0,
                    kept_in: Some(copy),
                },
            );
        }
    }

    /// Record an accepted rename survivor: `to` already carries the planned
    /// source's identity (the rename executed, its journal line lost to the
    /// crash). The fresh journal records the rename so undo can move it back.
    fn accept_survivor_rename(
        &mut self,
        index: usize,
        from: &Path,
        planned_source_identity: Option<FileIdentity>,
        to: &Path,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
    ) {
        let actual = self.fs.stat(to).ok().and_then(|info| info.identity);
        let confirmed = match (actual, planned_source_identity) {
            (Some(actual), Some(planned)) => actual == planned,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if !confirmed {
            outcome.failed.push(Failed {
                path: to.to_path_buf(),
                reason: "the rename survivor's identity could not be confirmed".to_string(),
            });
            return;
        }
        if let Err(error) = journal.write_now(
            self.fs,
            &Record::Renamed {
                step: index,
                from: from.to_string_lossy().to_string(),
                to: to.to_string_lossy().to_string(),
            },
        ) {
            fail_journal(outcome, to, error);
            return;
        }
        outcome.renamed += 1;
    }

    /// Whether a move's copy kept its source's attributes and modified date, which
    /// the content comparison cannot see. The reason names what is missing.
    fn metadata_landed(&mut self, source: &Path, copy: &Path) -> Result<(), String> {
        verify_metadata(self.fs, source, copy)
    }

    /// Re-prove a source deletion from disk, whatever the crashed journal says:
    /// the source must still be the planned file, and the copy that stands
    /// at the destination must still hold its content. `None` means the
    /// proof failed; the failure is already reported on the item.
    fn derive_deletion_proof(
        &mut self,
        source: &Path,
        planned_identity: Option<FileIdentity>,
        destination: Option<&Path>,
        outcome: &mut Outcome,
    ) -> Option<VerifiedSource> {
        let Some(destination) = destination else {
            outcome.failed.push(Failed {
                path: source.to_path_buf(),
                reason: "its copy's destination could not be found".to_string(),
            });
            return None;
        };
        let source_info = match self.fs.stat(source) {
            Ok(info) => info,
            Err(_) => {
                outcome.failed.push(Failed {
                    path: source.to_path_buf(),
                    reason: "the source disappeared since planning".to_string(),
                });
                return None;
            }
        };
        if let (Some(planned), Some(actual)) = (planned_identity, source_info.identity)
            && planned != actual
        {
            outcome.failed.push(Failed {
                path: source.to_path_buf(),
                reason: "the source changed since planning".to_string(),
            });
            return None;
        }
        let source_digest = match self.fs.fingerprint(source) {
            Ok(digest) => digest,
            Err(error) => {
                outcome.failed.push(Failed {
                    path: source.to_path_buf(),
                    reason: format!("the source could not be read: {error}"),
                });
                return None;
            }
        };
        if let Err(error) = self.fs.flush(destination) {
            outcome.failed.push(Failed {
                path: destination.to_path_buf(),
                reason: format!("its copy could not be flushed: {error}"),
            });
            return None;
        }
        let copy_digest = match self.fs.fingerprint(destination) {
            Ok(digest) => digest,
            Err(error) => {
                outcome.failed.push(Failed {
                    path: destination.to_path_buf(),
                    reason: format!("its copy could not be read back: {error}"),
                });
                return None;
            }
        };
        if copy_digest != source_digest {
            outcome.failed.push(Failed {
                path: source.to_path_buf(),
                reason: "the source and its copy no longer match".to_string(),
            });
            return None;
        }
        let copy = match self
            .metadata_landed(source, destination)
            .and_then(|()| read_copy(self.fs, destination))
        {
            Ok(copy) => copy,
            Err(reason) => {
                outcome.failed.push(Failed {
                    path: source.to_path_buf(),
                    reason,
                });
                return None;
            }
        };
        Some(VerifiedSource {
            identity: source_info.identity,
            fingerprint: source_digest.0,
            kept_in: Some(copy),
        })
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
        created_dirs: &BTreeMap<PathBuf, Option<FileIdentity>>,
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
                    // Without identities to compare, at least it is no link.
                    let same = match (made, actual) {
                        (Some(made), Some(actual)) => *made == actual,
                        _ => !info.is_link_or_placeholder(),
                    };
                    if !same {
                        return Err(
                            "the destination parent changed during the operation".to_string()
                        );
                    }
                }
                // A volume without identities (FAT, some shares) gave planning none
                // to record either. The folder is there and is no link.
                None if actual.is_none() && !info.is_link_or_placeholder() => {}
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
                let reason = "destination name taken; skipped by decision".to_string();
                // Undo and recovery must know that the file at this name is the
                // owner's, not this step's work.
                if let Err(error) = journal.write_now(
                    self.fs,
                    &Record::LeftOut {
                        step: Some(step_index),
                        path: destination.to_string_lossy().to_string(),
                        reason: reason.clone(),
                        by_choice: true,
                    },
                ) {
                    fail_journal(outcome, destination, error);
                }
                outcome.skipped.push(Skipped {
                    path: destination.to_path_buf(),
                    reason,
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
        dropped: &mut BTreeSet<usize>,
        created_dirs: &mut BTreeMap<PathBuf, Option<FileIdentity>>,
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
                let existing = self.fs.stat(&path).ok();
                let existing_is_dir = existing.as_ref().is_some_and(FileInfo::is_dir);
                // Planning refuses a destination that is a link; this one took the
                // name since. Merging would write wherever it points.
                if kind != super::OpKind::NewFolder
                    && existing.is_some_and(|info| info.is_dir() && info.is_link_or_placeholder())
                {
                    fail_item(
                        outcome,
                        &path,
                        "a link took the folder's name during the operation",
                    );
                    return;
                }
                // A copy or move merging into an existing folder is not a
                // new folder; anything else at the planned name goes through
                // the decision, whatever kind asked for the folder (H2).
                if existing_is_dir && kind != super::OpKind::NewFolder {
                    // Silent merge (PLAN §3.8: folders merge without a
                    // question unless a file and a folder share a name).
                    // The plan's children revalidate their parent against
                    // the folder the plan meant to create: the merged one
                    // is the baseline from here on, identity as it stands
                    // right now.
                    if let Ok(info) = self.fs.stat(&path) {
                        created_dirs.insert(path.clone(), info.identity);
                    }
                    // A folder that appeared since planning is someone else's and
                    // keeps its dates. When resuming it is more likely the crashed
                    // run's own, its line lost, and takes the planned ones.
                    let in_doubt = self.resuming && dir_times_position(steps, &path).is_some();
                    if !self.resuming {
                        dropped.extend(dir_times_position(steps, &path));
                    }
                    if let Err(error) = journal.append(
                        self.fs,
                        Record::FolderMerged {
                            step: index,
                            path: path.to_string_lossy().to_string(),
                            in_doubt,
                        },
                        now,
                    ) {
                        fail_journal(outcome, &path, error);
                    }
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
        created_dirs: &BTreeMap<PathBuf, Option<FileIdentity>>,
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

        if matches!(&steps[position].1, Step::CopyFile { size, .. } if *size >= LONG_COPY_BYTES)
            && let Err(error) = journal.flush(self.fs)
        {
            fail_journal(outcome, &destination, error);
            drop_paired_delete(steps, position, dropped_deletions);
            return;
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
                // owner to see (the owner's 2026-12-20 safety decision). A name that
                // was already taken is another file's, not a partial.
                if error.kind() != io::ErrorKind::AlreadyExists
                    && self.fs.stat(&destination).is_ok()
                {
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
        for reason in std::mem::take(&mut progress.lost) {
            let loss = Loss {
                path: destination.clone(),
                reason,
            };
            if outcome.losses.contains(&loss) {
                continue;
            }
            if let Err(error) = journal.write_now(
                self.fs,
                &Record::Lost {
                    path: loss.path.to_string_lossy().to_string(),
                    reason: loss.reason.clone(),
                },
            ) {
                fail_journal(outcome, &destination, error);
                drop_paired_delete(steps, position, dropped_deletions);
                return;
            }
            outcome.losses.push(loss);
        }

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
                    let copy = match self
                        .metadata_landed(source, &destination)
                        .and_then(|()| read_copy(self.fs, &destination))
                    {
                        Ok(copy) => copy,
                        Err(reason) => {
                            outcome.failed.push(Failed {
                                path: destination.clone(),
                                reason,
                            });
                            outcome.sources_left.push(source.to_path_buf());
                            drop_paired_delete(steps, position, dropped_deletions);
                            return;
                        }
                    };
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
                                kept_in: Some(copy),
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
        created_dirs: &BTreeMap<PathBuf, Option<FileIdentity>>,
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

    #[allow(clippy::too_many_arguments)]
    fn run_apply_dir_times(
        &mut self,
        index: usize,
        path: &Path,
        times: Times,
        attrs: Attrs,
        journal: &mut JournalWriter,
        outcome: &mut Outcome,
        now: Instant,
    ) {
        match self.fs.set_dir_info(path, times, attrs) {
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
                    reason: format!(
                        "the folder's dates and attributes could not be applied: {error}"
                    ),
                });
            }
        }
    }
}

/// Compare what a copy kept beside its content ([`metadata_kept`]), reading both
/// files now. Shared with undo.
pub(super) fn verify_metadata(fs: &mut dyn Fs, source: &Path, copy: &Path) -> Result<(), String> {
    let source_info = fs
        .stat(source)
        .map_err(|error| format!("the source could not be inspected: {error}"))?;
    let copy_info = fs
        .stat(copy)
        .map_err(|error| format!("the copy could not be inspected: {error}"))?;
    metadata_kept(&source_info, &copy_info)
}

/// [`VerifiedCopy::read`], with the failure in words.
pub(super) fn read_copy(fs: &mut dyn Fs, path: &Path) -> Result<VerifiedCopy, String> {
    VerifiedCopy::read(fs, path)
        .map_err(|error| format!("the copy could not be inspected: {error}"))
}

/// The destructive primitive, shared with undo: hold the source, prove it is
/// still the file that was planned and verified (identity, then content),
/// journal `DeleteIntent` carrying the verified fingerprint (written and
/// flushed), re-fingerprint to prove the held file did not change, delete
/// through the verified hold, and journal `SourceDeleted`. The copy that keeps the
/// content is held through the deletion too, unchanged since it was verified. Every
/// failure keeps the source and releases the holds.
///
/// `expected` is what the copy was verified against; the runner supplies it
/// for every move, and undo supplies the journal's recorded values.
///
/// Returns `Ok(true)` when the source was deleted.
pub(super) fn delete_source_verified(
    fs: &mut dyn Fs,
    source: &Path,
    step: usize,
    expected: &VerifiedSource,
    planned_identity: Option<FileIdentity>,
    journal: &mut JournalWriter,
    now: Instant,
) -> Result<bool, DeleteSourceError> {
    let copy = match &expected.kept_in {
        Some(copy) => Some(copy.hold(fs).map_err(DeleteSourceError::Failed)?),
        None => None,
    };
    let deleted = delete_held_source(fs, source, step, expected, planned_identity, journal, now);
    if let Some(copy) = copy {
        fs.release_hold(copy);
    }
    deleted
}

/// [`delete_source_verified`] with the copy already held.
fn delete_held_source(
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
        && hold.identity != Some(planned)
    {
        fs.release_hold(hold);
        return Err(DeleteSourceError::Failed(
            "the source is no longer the file this operation planned to move".to_string(),
        ));
    }
    if let Some(verified_identity) = expected.identity
        && hold.identity != Some(verified_identity)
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
    lost: Vec<String>,
}

impl<'c> RunProgress<'c> {
    fn new(control: &'c mut dyn JobControl) -> Self {
        RunProgress {
            control,
            destination_identity: None,
            copied: 0,
            cancelled_seen: false,
            lost: Vec::new(),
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

    fn lost(&mut self, what: &str) {
        self.lost.push(what.to_string());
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

/// The step that dates the folder at `path`: planned only for a folder the plan is to
/// make.
fn dir_times_position(steps: &[(usize, Step)], path: &Path) -> Option<usize> {
    steps.iter().position(
        |(_, step)| matches!(step, Step::ApplyDirTimes { path: dated, .. } if dated == path),
    )
}

/// Drop the paired `DeleteSource` that follows a failed or skipped copy, so a
/// source whose copy did not complete is never deleted.
fn drop_paired_delete(steps: &[(usize, Step)], position: usize, dropped: &mut BTreeSet<usize>) {
    if let Some(offset) = paired_delete_position(steps, position) {
        dropped.insert(offset);
    }
}

/// The paired `CopyFile` that precedes a `DeleteSource`, if any: the mirror
/// of [`paired_delete_position`].
fn paired_copy_position(steps: &[(usize, Step)], position: usize) -> Option<usize> {
    let source = match &steps[position].1 {
        Step::DeleteSource { source, .. } => source.clone(),
        _ => return None,
    };
    for offset in (0..position).rev() {
        match &steps[offset].1 {
            Step::CopyFile { source: other, .. } if *other == source => return Some(offset),
            Step::CopyFile { source: other, .. } if *other != source => return None,
            _ => {}
        }
    }
    None
}

/// Copies whose completion line never became durable: recovery could not prove them
/// mdfile's, so they are reported as uncertain.
fn report_unflushed(outcome: &mut Outcome, unflushed_copies: &mut Vec<PathBuf>) {
    for path in unflushed_copies.drain(..) {
        if !outcome.uncertain.contains(&path) {
            outcome.uncertain.push(path);
        }
    }
}

/// What the run leaves out and what it will lose, for its journal: a recovery or an
/// undo must know it too.
fn left_out_records(outcome: &Outcome) -> Vec<Record> {
    let left_out = |items: &[Skipped], by_choice| {
        items
            .iter()
            .map(|item| Record::LeftOut {
                step: None,
                path: item.path.to_string_lossy().to_string(),
                reason: item.reason.clone(),
                by_choice,
            })
            .collect::<Vec<_>>()
    };
    let mut records = left_out(&outcome.refused, false);
    records.append(&mut left_out(&outcome.skipped, true));
    records.extend(outcome.losses.iter().map(|loss| Record::Lost {
        path: loss.path.to_string_lossy().to_string(),
        reason: loss.reason.clone(),
    }));
    records
}

/// The tail execute and resume share: the completed computation, the durable
/// `Done` line, and the final flush. A failure anywhere here leaves
/// `completed` false — a caller must never see a completed claim the journal
/// cannot prove.
fn finish_run(
    fs: &mut dyn Fs,
    journal: &mut JournalWriter,
    mut outcome: Outcome,
    unflushed_copies: &mut Vec<PathBuf>,
) -> Result<Outcome, RunError> {
    outcome.completed = outcome.failed.is_empty()
        && outcome.skipped.is_empty()
        && outcome.refused.is_empty()
        && outcome.losses.is_empty()
        && outcome.uncertain.is_empty()
        && outcome.sources_left.is_empty()
        && !outcome.cancelled;
    if let Err(_error) = journal.write_now(
        fs,
        &Record::Done {
            completed: outcome.completed,
        },
    ) {
        // The Done line's flush carries the batched completion records;
        // while they sit unflushed they are uncertain. The run never wrote a
        // durable Done line, so it is NOT complete however far it got.
        outcome.completed = false;
        if journal.batch_undurable() {
            report_unflushed(&mut outcome, unflushed_copies);
        }
        return Err(RunError::Stopped(Box::new(outcome)));
    }
    if journal.flush(fs).is_err() {
        outcome.completed = false;
        if journal.batch_undurable() {
            report_unflushed(&mut outcome, unflushed_copies);
        }
        return Err(RunError::Stopped(Box::new(outcome)));
    }
    Ok(outcome)
}

/// One `RemoveDirIfEmpty` step, shared by execute and resume: the directory's
/// own times, read while planning, ride on the record so undo can recreate a moved source folder as
/// it was. A child that appeared survives and the folder is reported left
/// behind (PLAN §5.4). `Err(())` means the removal happened but its record is
/// lost: the caller stops with the partial outcome (PLAN §5.4).
fn run_remove_dir_if_empty(
    fs: &mut dyn Fs,
    index: usize,
    path: &Path,
    (times, attrs): (Times, Attrs),
    journal: &mut JournalWriter,
    outcome: &mut Outcome,
) -> Result<(), ()> {
    let record = Record::DirRemoved {
        step: index,
        path: path.to_string_lossy().to_string(),
        times,
        attrs,
    };
    match fs.remove_dir_if_empty(path) {
        Ok(()) => {
            if let Err(_error) = journal.write_now(fs, &record) {
                return Err(());
            }
            outcome.deleted_sources += 1;
            Ok(())
        }
        Err(_) => {
            outcome.sources_left.push(path.to_path_buf());
            Ok(())
        }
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
