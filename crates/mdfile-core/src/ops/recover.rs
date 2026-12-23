//! Crash recovery: reconcile a crashed run's journal with the world (PLAN §5.4:
//! "After a crash or power loss, each unfinished copy is reconciled with the
//! journal").
//!
//! The journal's valid prefix says what the run believed; the live filesystem
//! says what survived. [`reconcile`] folds the records in order and classifies
//! every planned step against the disk, one verdict per step, for the resume
//! executor to act on.
//!
//! What a verdict is, and what it honestly is not:
//!
//! - A matching `DestIdentity` record proves that the file began as ours: that
//!   identity came from the destination handle while our stream held the name. It
//!   does not prove that nobody has worked in the file since, so it is
//!   `OursIncomplete`, and resume copies over it, only while everything in it is
//!   also in the source ([`Fs::adds_nothing`]). Anything more is `Uncertain`.
//! - A content fingerprint equal to the source's *current* fingerprint is
//!   strong evidence of a complete copy ([`StepVerdict::CompleteSurvivor`]),
//!   but it is evidence, not ownership: it is claimed only when no identity
//!   was recorded, and only against a source that is still present and still
//!   the planned file. A fingerprint against a changed or vanished source
//!   proves nothing about the past, so those ask instead.
//! - Size is never proof of completeness anywhere in this module. A
//!   destination with the planned size and different bytes is
//!   [`StepVerdict::Uncertain`], and no file is ever deleted merely because
//!   its completion line is missing.
//! - Accepting such a copy finishes the step and claims nothing: undo keeps it.
//! - A name that was already taken at planning is on record. The caller's decision
//!   about it still holds, and the file that had it is never taken for ours.
//! - A journal that was gone on with or undone says so, and offers nothing more
//!   ([`RecoverError::TakenOver`], [`RecoverError::Undo`]).
//! - What this process recovers, no other process may be running: [`reconcile`]
//!   takes the journal for itself first ([`Fs::journal_claim`]) and refuses with
//!   [`RecoverError::InUse`] when another one owns it.
//! - Reconcile is read-only against the world: stats, fingerprints and journal
//!   reads. It never creates, writes, renames or deletes anything; every
//!   action belongs to the resume executor.
//! - Steps past a torn tail are not trusted to have happened: they classify
//!   purely from the disk, like any step without a completion line. The
//!   report carries the tear; it does not guess what the torn records said.
//! - A journal carrying a record kind this build does not know is refused,
//!   not classified: a newer build wrote it, and no decision may be made from
//!   a prefix that stops there.
//!
//! Known gaps, honestly: identity comparison needs a volume that answers
//! identity queries; where it cannot (and no fingerprint can be matched),
//! the verdict is `Uncertain` and the file is kept and reported, never
//! deleted on metadata alone. Identities may be reused by a filesystem after
//! a deletion — the fingerprint and the flushed `DeleteIntent` records are
//! what keep a reused identity from being mistaken for the same file.

use super::OpKind;
use super::bin::BinTicket;
use super::fs::{Attrs, FileIdentity, FileInfo, Fs, TIME_TOLERANCE_SECS, Times, same_file};
use super::journal::{JournalEnd, Record, Standing, read_journal_checked, standing, takeovers};
use super::plan::{ConflictChoice, Loss, Step, retarget_from};
use super::replace::{SwapFacts, Swaps, in_backup, is_gone, volume_of};
use super::run::Skipped;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

/// What reconciliation says about one step's fate on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepVerdict {
    /// The journal records this step finished.
    Completed,
    /// Nothing of this step is on disk; resume may simply run it. A replacement may have
    /// put the old file aside: see [`Reconciliation::set_aside`].
    NotStarted,
    /// The destination's identity matches the DestIdentity recorded while our
    /// stream held it, and nothing is in it that its source does not have: mdfile's
    /// own incomplete file. Resume may copy over it.
    /// Also covers a rename whose `to` carries the step's source identity but
    /// whose journal line was lost to the crash.
    OursIncomplete,
    /// The destination's content matches the source's fingerprint as of now
    /// (copy), whoever put it there, or `to` matches a lost-line rename's identity: complete, but
    /// the completion line is missing. Offer to accept it as done.
    CompleteSurvivor,
    /// A flushed DeleteIntent exists but no SourceDeleted: the source still
    /// awaits its verified deletion. Resume proves it again against the copy that
    /// stands now, then deletes through the hold. If the
    /// source is already gone, the flushed intent authorizes exactly that:
    /// verdict Completed. If the source is present but no longer matches the
    /// intent, it is SourceChanged — never delete.
    SourceDeletePending,
    /// A different file identity lives at the destination than the recorded
    /// DestIdentity: someone else's file now. Leave untouched.
    Foreign,
    /// A real-name file whose ownership or contents cannot be established:
    /// keep and report, never delete on metadata alone.
    Uncertain { reason: String },
    /// The source is missing or changed since the plan: keep the destination
    /// and ask.
    SourceChanged { reason: String },
    /// The run skipped this step because its name was taken. Whatever stands there is
    /// not this step's work.
    LeftOut { reason: String },
}

/// How far the run got with one step, per the journal's valid prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepState {
    /// A completion record for this step exists.
    Completed,
    /// A `Cancelled` record names this step.
    Cancelled,
    /// An `ItemFailed` record names this step.
    Failed(String),
    /// No record decides this step's state; the run was cut before it could.
    Unwritten,
}

/// One planned step's reconciliation: where the run got to, and what the disk
/// says now. `dest_identity` carries the step's journalled `DestIdentity`
/// record, if any — the identity resume re-proves ownership against under a
/// hold before removing an incomplete copy of ours (the verdict alone is a
/// reconcile-time snapshot; this is the durable fact it rests on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepReconciliation {
    pub step: usize,
    pub state: StepState,
    pub verdict: StepVerdict,
    pub dest_identity: Option<FileIdentity>,
    /// The content the verdict rests on, for a copy that is complete: resume acts on
    /// the file only while it still holds exactly this.
    pub proven: Option<Vec<u8>>,
    /// Set for a finished copy step whose file was only accepted: it has the content, and
    /// nothing shows that this job made it.
    pub accepted: bool,
    /// The folder the run made, by the identity its record gives; `Some(None)` where the
    /// volume has none.
    pub created: Option<Option<FileIdentity>>,
    /// The folder was there already and only took in what was planned; the value is the
    /// record's [`in_doubt`](Record::FolderMerged).
    pub merged: Option<bool>,
    /// How far a [`Step::Replace`] got.
    pub swap: SwapFacts,
}

impl StepReconciliation {
    /// A step that is new to the job.
    pub(super) fn not_started(step: usize) -> Self {
        StepReconciliation {
            step,
            state: StepState::Unwritten,
            verdict: StepVerdict::NotStarted,
            dest_identity: None,
            proven: None,
            accepted: false,
            created: None,
            merged: None,
            swap: SwapFacts::default(),
        }
    }
}

/// A flushed `DeleteIntent`, carried to the resume executor verbatim: the
/// permission to delete one source, proven by the identity and content
/// fingerprint the copy was verified against. `source` is the path the
/// intent names (the resume accounting re-records it verbatim into its
/// fresh journal); the engine's verified-deletion primitive takes the
/// identity and fingerprint directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteIntentRecord {
    pub source: PathBuf,
    pub identity: Option<FileIdentity>,
    pub fingerprint: Vec<u8>,
}

/// What had a name that was taken when the job was planned; see [`Record::NameTaken`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taken {
    pub identity: Option<FileIdentity>,
    /// Its size and modified date. `None` where an older version wrote the journal.
    pub seen: Option<(u64, i64)>,
}

impl Taken {
    /// Whether `info` shows that very file, unchanged.
    pub(super) fn is_still(&self, info: &FileInfo) -> bool {
        info.identity == self.identity && self.seen == Some((info.size, info.times.modified))
    }
}

/// The whole reconciliation of one crashed run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciliation {
    /// The operation kind, from the journal header.
    pub kind: OpKind,
    /// How the journal ends: `Complete` or `TornTail` (both classifiable).
    /// An `UnknownRecord` end is refused via [`RecoverError`] instead.
    pub end: JournalEnd,
    /// A `Done` record exists.
    pub done_recorded: bool,
    /// The `Done` record claimed `completed: true`.
    pub done_completed: bool,
    /// One reconciliation per planned step, in plan order, index-aligned with
    /// `plan`.
    pub steps: Vec<StepReconciliation>,
    /// Real-name files kept and reported: everything an `UncertainFile`
    /// record journalled, plus every fresh `Uncertain` finding of this pass.
    /// Deduplicated by path.
    pub uncertain: Vec<(PathBuf, String)>,
    /// What planning refused, what the owner's decisions skipped before the run, and
    /// what finished copies could not keep, as the journal lists them.
    pub refused: Vec<Skipped>,
    pub skipped: Vec<Skipped>,
    pub losses: Vec<Loss>,
    /// The names that were taken at planning time and both files were to be kept, with
    /// what had them.
    pub taken: BTreeMap<PathBuf, Taken>,
    /// Every other name that turns out to be taken was to be answered the same way
    /// ([`Record::KeepsBoth`]).
    pub keeps_both: bool,
    /// The owner's answers for single names, which come before both ([`Record::Answered`]).
    pub answers: BTreeMap<PathBuf, ConflictChoice>,
    /// The steps exactly as the `Plan` record carries them, in order. The
    /// planned destinations here are NOT rewritten by `Retargeted` records —
    /// the classification (and `steps`) works on the retargeted names, this
    /// field keeps what was planned.
    pub plan: Vec<Step>,
    /// The steps with every `Retargeted` rewrite applied: the names the
    /// crashed run actually worked on, and the names reconciliation
    /// classified against. A resume must execute THESE steps and re-journal
    /// [`Record::Retargeted`] first — rebuilding the job from [`Self::plan`]
    /// alone would fingerprint and re-record the planned names, which a
    /// keep-both decision may have given to someone else's file.
    pub working: Vec<Step>,
    /// Every `Retargeted` record in journal order, as `(step, from, to)`.
    /// Resume journals them back into its fresh journal before anything
    /// else, keeping the convention that the rewrite line precedes any
    /// record at the fresh name.
    pub retargets: Vec<(usize, String, String)>,
    /// The journal path this reconciliation was read from. A resume must
    /// never write its fresh journal here: the crashed journal is retained
    /// untouched, and appending to it would forge a second header and plan.
    pub journal_path: PathBuf,
    /// Every flushed `DeleteIntent` by step index, as recorded. A step whose
    /// source the intent already consumed (verdict `Completed`) still carries
    /// its record here: it is the proof of what authorized the deletion.
    pub delete_intents: BTreeMap<usize, DeleteIntentRecord>,
    /// The items that are in the Recycle Bin, by step index: those the journal has a
    /// ticket for, and those this pass found there.
    pub tickets: BTreeMap<usize, BinTicket>,
    /// The steps whose items were handed over for the Recycle Bin and never heard of
    /// again; see [`Self::sent_before`]. False: whoever had it may not have ended.
    pub handed_over: BTreeMap<usize, bool>,
    /// Old files that a replacement has put aside and that are in their backups still: where
    /// each one was, and where it is. A resume sends those whose new file is in place to the
    /// bin, and goes on with the others. A cancelled job has no resume: there they stay until
    /// the job is undone or the owner deletes them.
    pub set_aside: Vec<(PathBuf, PathBuf)>,
    /// New files at the temporary names they were copied to. A resume uses or removes them,
    /// and an undo removes them; a cancelled job has only the latter.
    pub temporaries: Vec<PathBuf>,
}

impl Reconciliation {
    /// Items that are at their place although they were sent to the Recycle Bin before,
    /// with no answer. A resume sends them again. Most never left; but the owner may also
    /// have put one back by hand, and nothing on the disk tells the two apart, so a resume
    /// has to be offered with these named.
    pub fn sent_before(&self) -> Vec<&Path> {
        self.handed_over
            .keys()
            .filter(|step| {
                self.steps
                    .get(**step)
                    .is_some_and(|found| found.verdict == StepVerdict::NotStarted)
            })
            .map(|step| self.working[*step].primary_path())
            .collect()
    }
}

/// Why a journal could not be reconciled.
///
/// `std::io::Error` implements neither `Clone` nor `PartialEq`, so the traits
/// the contract requires are written by hand below: a journal error clones
/// into a fresh `io::Error` carrying the same kind and message, and two
/// journal errors compare equal on kind and message. The shape of the enum is
/// exactly as agreed — `Journal` carries the `io::Error` itself.
#[derive(Debug)]
pub enum RecoverError {
    /// The journal could not be read from the filesystem.
    Journal(io::Error),
    /// The journal carries a record kind this build does not know: refuse.
    /// A newer build wrote it, and no decision may be made from a prefix
    /// that stops there.
    UnknownRecord { seq: u64, kind: String },
    /// Another process owns the journal: its job is still running.
    InUse,
    /// Another journal has taken over: the job was gone on with there, or undone.
    TakenOver { by: PathBuf, undo: bool },
    /// This is what an undo of `original` wrote, no job to go on with. One that is not
    /// `finished` was cut; undoing `original` again does the rest.
    Undo { original: PathBuf, finished: bool },
    /// Missing, empty, or no readable Header/Plan prefix.
    NoJournal,
    /// A structural problem the parser accepted but reconciliation cannot
    /// use (e.g. Plan record missing while later records exist).
    Malformed(String),
}

// std::io::Error implements neither Clone nor PartialEq/Eq, so the traits the
// contract requires are written by hand: an io error's identity is its kind
// and its text, and the reconciliation errors clone and compare exactly like
// the rest of the report.
impl Clone for RecoverError {
    fn clone(&self) -> Self {
        match self {
            RecoverError::Journal(error) => {
                RecoverError::Journal(io::Error::new(error.kind(), error.to_string()))
            }
            RecoverError::UnknownRecord { seq, kind } => RecoverError::UnknownRecord {
                seq: *seq,
                kind: kind.clone(),
            },
            RecoverError::InUse => RecoverError::InUse,
            RecoverError::TakenOver { by, undo } => RecoverError::TakenOver {
                by: by.clone(),
                undo: *undo,
            },
            RecoverError::Undo { original, finished } => RecoverError::Undo {
                original: original.clone(),
                finished: *finished,
            },
            RecoverError::NoJournal => RecoverError::NoJournal,
            RecoverError::Malformed(what) => RecoverError::Malformed(what.clone()),
        }
    }
}

impl PartialEq for RecoverError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (RecoverError::Journal(a), RecoverError::Journal(b)) => {
                a.kind() == b.kind() && a.to_string() == b.to_string()
            }
            (
                RecoverError::UnknownRecord { seq: a, kind: b },
                RecoverError::UnknownRecord { seq: c, kind: d },
            ) => a == c && b == d,
            (RecoverError::InUse, RecoverError::InUse)
            | (RecoverError::NoJournal, RecoverError::NoJournal) => true,
            (RecoverError::Malformed(a), RecoverError::Malformed(b)) => a == b,
            (
                RecoverError::TakenOver { by: a, undo: x },
                RecoverError::TakenOver { by: b, undo: y },
            ) => a == b && x == y,
            (
                RecoverError::Undo {
                    original: a,
                    finished: x,
                },
                RecoverError::Undo {
                    original: b,
                    finished: y,
                },
            ) => a == b && x == y,
            _ => false,
        }
    }
}

impl Eq for RecoverError {}

impl core::fmt::Display for RecoverError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            RecoverError::Journal(error) => write!(f, "the journal could not be read: {error}"),
            RecoverError::UnknownRecord { seq, kind } => write!(
                f,
                "record {seq} has the unknown kind '{kind}'; a newer build wrote this journal"
            ),
            RecoverError::InUse => write!(f, "this operation is still running"),
            RecoverError::TakenOver { by, undo: false } => {
                write!(f, "the operation was continued in {}", by.display())
            }
            RecoverError::TakenOver { by, undo: true } => {
                write!(f, "the operation was undone in {}", by.display())
            }
            RecoverError::Undo { original, .. } => {
                write!(f, "this is the undo of {}", original.display())
            }
            RecoverError::NoJournal => {
                write!(
                    f,
                    "no readable journal: missing, empty, or no header and plan"
                )
            }
            RecoverError::Malformed(what) => write!(f, "the journal is malformed: {what}"),
        }
    }
}

/// The journal-wide facts `fold_record` fills in: everything that is not
/// one step's fold.
#[derive(Debug)]
struct JournalFacts {
    delete_intents: BTreeMap<usize, DeleteIntentRecord>,
    uncertain: Vec<(PathBuf, String)>,
    done_recorded: bool,
    done_completed: bool,
    refused: Vec<Skipped>,
    skipped: Vec<Skipped>,
    losses: Vec<Loss>,
    taken: BTreeMap<PathBuf, Taken>,
    keeps_both: bool,
    answers: BTreeMap<PathBuf, ConflictChoice>,
}

/// One step's journalled facts, folded from the valid prefix in order.
#[derive(Clone, Debug, Default)]
struct StepFold {
    dest_identity: Option<FileIdentity>,
    copied: bool,
    accepted: bool,
    copied_fingerprint: Option<Vec<u8>>,
    verified: bool,
    renamed: bool,
    folder_created: Option<Option<FileIdentity>>,
    folder_merged: Option<bool>,
    left_out: Option<String>,
    dir_times_applied: bool,
    dir_removed: bool,
    source_deleted: bool,
    delete_intent: Option<DeleteIntentRecord>,
    cancelled: bool,
    failed: Option<String>,
    /// The item was handed to Windows, and no later line says what came of it. False
    /// inside: whoever had it may not have ended.
    recycle_open: Option<bool>,
    ticket: Option<BinTicket>,
    swap: SwapFacts,
}

/// Read-only against the world: stats, fingerprints and journal reads only.
/// Reconcile never creates, writes, renames or deletes anything.
pub fn reconcile(fs: &mut dyn Fs, journal_path: &Path) -> Result<Reconciliation, RecoverError> {
    match fs.journal_claim(journal_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(RecoverError::NoJournal);
        }
        Err(error) if error.kind() == io::ErrorKind::ResourceBusy => {
            return Err(RecoverError::InUse);
        }
        Err(error) => return Err(RecoverError::Journal(error)),
    }
    let (entries, end) = match read_journal_checked(fs, journal_path) {
        Ok(read) => read,
        // A missing journal is not a read failure: there is nothing to
        // reconcile (the crash happened before the journal existed).
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(RecoverError::NoJournal);
        }
        Err(error) => return Err(RecoverError::Journal(error)),
    };
    // A newer build wrote this journal: refuse to decide from a prefix that
    // stops at a record this build does not know.
    let end = match end {
        JournalEnd::UnknownRecord { seq, kind } => {
            return Err(RecoverError::UnknownRecord { seq, kind });
        }
        JournalEnd::Complete => JournalEnd::Complete,
        JournalEnd::TornTail => JournalEnd::TornTail,
    };

    let mut kind: Option<OpKind> = None;
    let mut plan: Vec<Step> = Vec::new();
    let mut plan_seen = false;
    let mut run_records_before_plan = 0usize;
    let mut folds: Vec<StepFold> = Vec::new();
    let mut working: Vec<Step> = Vec::new();
    let mut retargets: Vec<(usize, String, String)> = Vec::new();
    let mut journal_facts = JournalFacts {
        delete_intents: BTreeMap::new(),
        uncertain: Vec::new(),
        done_recorded: false,
        done_completed: false,
        refused: Vec::new(),
        skipped: Vec::new(),
        losses: Vec::new(),
        taken: BTreeMap::new(),
        keeps_both: false,
        answers: BTreeMap::new(),
    };
    if let Some((by, undo)) = takeovers(fs, journal_path)
        .map_err(RecoverError::Journal)?
        .pop()
    {
        return Err(RecoverError::TakenOver { by, undo });
    }
    match standing(fs, journal_path, &entries).map_err(RecoverError::Journal)? {
        Standing::Counts => {}
        // Nothing runs before the older journal hands over, so this one has nothing to say.
        Standing::NeverTookOver(_) => return Err(RecoverError::NoJournal),
        Standing::PassedOver { by, undo } => return Err(RecoverError::TakenOver { by, undo }),
    }

    for entry in &entries {
        match &entry.record {
            Record::Undoes { journal } => {
                return Err(RecoverError::Undo {
                    original: journal.into(),
                    finished: entries
                        .iter()
                        .any(|entry| matches!(entry.record, Record::Done { .. })),
                });
            }
            Record::Continues { .. } => {}
            Record::Header { kind: header } => {
                if kind.is_none() {
                    kind = Some(*header);
                }
            }
            Record::Plan { steps } => {
                if run_records_before_plan > 0 {
                    return Err(RecoverError::Malformed(
                        "the plan record appears after run records".to_string(),
                    ));
                }
                plan = steps.clone();
                plan_seen = true;
                working = steps.clone();
                folds = steps.iter().map(|_| StepFold::default()).collect();
            }
            record => {
                // What the run leaves out is written ahead of the plan.
                let known_ahead = matches!(
                    record,
                    Record::LeftOut { step: None, .. }
                        | Record::Lost { .. }
                        | Record::NameTaken { .. }
                        | Record::KeepsBoth
                        | Record::Answered { .. }
                );
                if !plan_seen && !known_ahead {
                    run_records_before_plan += 1;
                }
                fold_record(
                    record,
                    &mut folds,
                    &mut working,
                    &mut retargets,
                    &mut journal_facts,
                );
            }
        }
    }

    let kind = kind.ok_or(RecoverError::NoJournal)?;
    if !plan_seen {
        if run_records_before_plan > 0 {
            return Err(RecoverError::Malformed(
                "the journal has run records but no plan record".to_string(),
            ));
        }
        // Header and nothing else: nothing was planned, nothing to reconcile.
        return Err(RecoverError::NoJournal);
    }

    let mut set_aside = Vec::new();
    let mut temporaries = Vec::new();
    for index in 0..working.len() {
        let step = working[index].clone();
        let Step::Replace {
            destination,
            temporary,
            old,
            backup,
            ..
        } = &step
        else {
            continue;
        };
        let copy = match (temporary, index.checked_sub(1)) {
            (Some(_), Some(copy)) => {
                let copy = &folds[copy];
                (copy.dest_identity, copy.copied_fingerprint.clone())
            }
            _ => (None, None),
        };
        let swap = &mut folds[index].swap;
        swap.settle(fs, &step, (copy.0, copy.1.as_deref()));
        let placed = swap.placed.clone();
        if in_backup(fs, &step) {
            set_aside.push((old.path.clone(), backup.clone()));
        }
        let Some(temporary) = temporary else {
            continue;
        };
        for loss in &mut journal_facts.losses {
            if loss.path == *temporary {
                loss.path = destination.clone();
            }
        }
        if fs.stat(temporary).is_ok() {
            temporaries.push(temporary.clone());
        } else if is_gone(fs, temporary, volume_of(&step)) {
            journal_facts
                .uncertain
                .retain(|(path, _)| path != temporary);
        }
        // From here on the copy is known by the name it has now.
        if let (Some(name), Step::CopyFile { destination, .. }) = (placed, &mut working[index - 1])
        {
            *destination = name;
        }
    }

    // The journal says that a rename was done as soon as it was. Its volume may never have
    // written it down, and then the power went.
    let mut taken_back = working.iter().enumerate().any(|(index, step)| {
        matches!(step, Step::Replace { .. })
            && folds[index].renamed
            && folds[index].swap.placed.is_none()
    });
    for index in 0..working.len() {
        if matches!(working[index], Step::Rename { .. })
            && folds[index].renamed
            && !rename_stands(fs, &working, &folds, index)
        {
            folds[index].renamed = false;
            taken_back = true;
        }
    }

    let swaps = Swaps::of(working.iter());
    let mut steps = Vec::with_capacity(working.len());
    let mut tickets = BTreeMap::new();
    // The names earlier steps have put something at, as most volumes compare them.
    let name_of = |path: &Path| path.to_string_lossy().to_lowercase();
    let mut used: BTreeSet<String> = BTreeSet::new();
    for (index, step) in working.iter().enumerate() {
        let fold = &folds[index];
        let state = step_state(step, fold);
        let mut proven = None;
        let verdict = match step {
            _ if let Some(reason) = &fold.left_out => StepVerdict::LeftOut {
                reason: reason.clone(),
            },
            // The copy this deletion would rest on was never made.
            Step::DeleteSource { .. }
                if let Some(reason) = paired_copy_index(&working, index)
                    .and_then(|copy| folds[copy].left_out.as_ref()) =>
            {
                StepVerdict::LeftOut {
                    reason: reason.clone(),
                }
            }
            // A journalled completion is not proof the bytes survived a
            // power cut: unflushed copy content collapses while the line
            // stays durable, so the content the `Copied` line recorded is
            // re-proven against the live file. The times a
            // `DirTimesApplied` line claims are compared the same way —
            // the folder being there is not the goal state.
            Step::CopyFile { .. } if state == StepState::Completed => {
                proven = fold.copied_fingerprint.clone();
                classify_completed_copy(fs, step, fold)
            }
            // A new folder asked for by name whose creation the journal
            // cannot prove: the folder standing at the planned name may be
            // the crash's unjournalled work or the user's own, and the
            // difference cannot be established. Keep and report — a new
            // folder is the one kind whose goal is a NEW name, so "the
            // folder is there" is not proof the step's goal holds.
            Step::CreateDir { path, .. }
                if kind == OpKind::NewFolder
                    && fold.folder_created.is_none()
                    && stands_as_planned(fs, path, &journal_facts.taken) =>
            {
                StepVerdict::NotStarted
            }
            Step::CreateDir { path, .. }
                if kind == OpKind::NewFolder && fold.folder_created.is_none() =>
            {
                match fs.stat(path) {
                    Ok(info) if info.is_dir() => StepVerdict::Uncertain {
                        reason: "a folder stands at the planned name, but the journal cannot \
                                 prove this job created it"
                            .to_string(),
                    },
                    _ => classify_folder_path(fs, path),
                }
            }
            Step::ApplyDirTimes { path, times, attrs } => {
                classify_dir_times(fs, path, *times, *attrs)
            }
            // The backup of a file that has not been replaced yet, or never will be.
            Step::Recycle { .. }
                if fold.recycle_open.is_none()
                    && fold.ticket.is_none()
                    && swaps
                        .sent_by(index)
                        .is_some_and(|swap| !folds[swap].swap.replaces(&working[swap])) =>
            {
                StepVerdict::NotStarted
            }
            Step::Recycle {
                source,
                source_identity,
                ..
            } => {
                let (verdict, ticket) = super::recycle::classify(
                    fs,
                    source,
                    *source_identity,
                    fold.recycle_open.is_some(),
                    &fold.ticket,
                );
                tickets.extend(ticket.map(|ticket| (index, ticket)));
                verdict
            }
            // What was in it is back, so the folder is.
            Step::RemoveDirIfEmpty { path, .. } if taken_back => classify_remove_dir(fs, path),
            _ if state == StepState::Completed => StepVerdict::Completed,
            // The name was taken before this step's turn, and both files are to be kept:
            // it would have noted a name of its own before it wrote anything.
            Step::CopyFile { .. } | Step::Rename { .. } | Step::CreateDir { .. }
                if fold.dest_identity.is_none()
                    && let Some(verdict) = before_its_turn(
                        fs,
                        step,
                        &journal_facts.taken,
                        used.contains(&name_of(step.primary_path())),
                    ) =>
            {
                verdict
            }
            _ => classify_step(
                fs,
                step,
                fold,
                // Only a verified copy says anything about its source: an unfinished
                // one differs because it is unfinished.
                paired_copy_index(&working, index)
                    .filter(|copy| step_completed(&working[*copy], &folds[*copy]))
                    .map(|copy| working[copy].primary_path()),
                rename_predecessor_done(&working, &folds, index),
                &mut proven,
            ),
        };
        // A fresh Uncertain finding joins the report alongside the records.
        if let StepVerdict::Uncertain { reason } = &verdict {
            push_uncertain(
                &mut journal_facts.uncertain,
                step.primary_path().to_path_buf(),
                reason.clone(),
            );
        }
        if matches!(
            step,
            Step::CopyFile { .. } | Step::Rename { .. } | Step::Replace { .. }
        ) && !matches!(
            verdict,
            StepVerdict::NotStarted | StepVerdict::LeftOut { .. }
        ) {
            used.insert(name_of(step.primary_path()));
        }
        steps.push(StepReconciliation {
            step: index,
            state,
            verdict,
            dest_identity: fold.dest_identity,
            proven,
            accepted: fold.accepted,
            created: fold.folder_created,
            merged: fold.folder_merged,
            swap: fold.swap.clone(),
        });
    }

    Ok(Reconciliation {
        kind,
        end,
        done_recorded: journal_facts.done_recorded,
        done_completed: journal_facts.done_completed,
        steps,
        uncertain: journal_facts.uncertain,
        refused: journal_facts.refused,
        skipped: journal_facts.skipped,
        losses: journal_facts.losses,
        taken: journal_facts.taken,
        answers: journal_facts.answers,
        keeps_both: journal_facts.keeps_both,
        plan,
        working,
        retargets,
        journal_path: journal_path.to_path_buf(),
        delete_intents: journal_facts.delete_intents,
        tickets,
        handed_over: folds
            .iter()
            .enumerate()
            .filter_map(|(index, fold)| Some((index, fold.recycle_open?)))
            .collect(),
        set_aside,
        temporaries,
    })
}

/// Fold one run record into the per-step facts (and the journal-wide ones).
/// Records naming a step the plan does not have are ignored: the valid prefix
/// is trusted, and a writer bug there must not make reconciliation invent a
/// step.
fn fold_record(
    record: &Record,
    folds: &mut [StepFold],
    working: &mut [Step],
    retargets: &mut Vec<(usize, String, String)>,
    journal_facts: &mut JournalFacts,
) {
    match record {
        Record::DestIdentity { step, identity } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.dest_identity = Some(*identity);
            }
        }
        Record::Copied {
            step, fingerprint, ..
        }
        | Record::Accepted {
            step, fingerprint, ..
        } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.copied = true;
                fold.accepted = matches!(record, Record::Accepted { .. });
                fold.copied_fingerprint = Some(fingerprint.clone());
            }
        }
        Record::Verified { step } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.verified = true;
            }
        }
        Record::Renamed { step, from, to } | Record::Moving { step, from, to } => {
            let done = matches!(record, Record::Renamed { .. });
            if let (Some(fold), Some(planned)) = (folds.get_mut(*step), working.get(*step)) {
                fold.renamed |= done;
                fold.swap.note(planned, from, to, done);
            }
        }
        Record::FolderCreated { step, identity, .. } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.folder_created = Some(*identity);
            }
        }
        Record::FolderMerged { step, in_doubt, .. } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.folder_merged = Some(*in_doubt);
            }
        }
        Record::LeftOut {
            step,
            path,
            reason,
            by_choice,
        } => {
            if let Some(step) = step {
                if let Some(fold) = folds.get_mut(*step) {
                    fold.left_out = Some(reason.clone());
                }
                return;
            }
            let item = Skipped {
                path: PathBuf::from(path),
                reason: reason.clone(),
            };
            if *by_choice {
                journal_facts.skipped.push(item);
            } else {
                journal_facts.refused.push(item);
            }
        }
        Record::Lost { path, reason } => {
            let loss = Loss {
                path: PathBuf::from(path),
                reason: reason.clone(),
            };
            if !journal_facts.losses.contains(&loss) {
                journal_facts.losses.push(loss);
            }
        }
        Record::DirTimesApplied { step } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.dir_times_applied = true;
            }
        }
        Record::DirRemoved { step, .. } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.dir_removed = true;
            }
        }
        Record::SourceDeleted { step } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.source_deleted = true;
            }
        }
        Record::DeleteIntent {
            step,
            source,
            identity,
            fingerprint,
        } => {
            let intent = DeleteIntentRecord {
                source: PathBuf::from(source),
                identity: *identity,
                fingerprint: fingerprint.clone(),
            };
            if let Some(fold) = folds.get_mut(*step) {
                fold.delete_intent = Some(intent.clone());
            }
            journal_facts.delete_intents.insert(*step, intent);
        }
        Record::Cancelled { step } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.cancelled = true;
            }
        }
        Record::ItemFailed { step, reason } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.failed = Some(reason.clone());
                fold.recycle_open = None;
            }
        }
        // What is not known stays open: the next look may find it.
        Record::RecycleIntent { step, modified } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.recycle_open = Some(true);
            }
            if let Some(Step::Recycle { modified: seen, .. }) = working.get_mut(*step) {
                *seen = *modified;
            }
        }
        Record::RecycleUnknown { step, ended, .. } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.recycle_open = Some(*ended);
            }
        }
        Record::Recycled { step, ticket } => {
            if let Some(fold) = folds.get_mut(*step) {
                fold.recycle_open = None;
                fold.ticket = Some(ticket.clone());
            }
        }
        Record::UncertainFile { path, .. } => {
            push_uncertain(
                &mut journal_facts.uncertain,
                PathBuf::from(path),
                "journalled as uncertain during the run".to_string(),
            );
        }
        Record::Retargeted { step, from, to } => {
            // The runner rewrote this step's destination in memory, and a folder's
            // with everything in it (`retarget_from`); the
            // Plan record keeps the planned names. Apply the same rewrite so
            // classification sees the names the run actually wrote to, and
            // carry the record so a resume can re-journal the rewrite before
            // anything lands at the fresh name.
            retargets.push((*step, from.clone(), to.clone()));
            retarget_from(
                working.iter_mut().skip(*step),
                Path::new(from),
                Path::new(to),
            );
        }
        Record::Done { completed } => {
            journal_facts.done_recorded = true;
            journal_facts.done_completed = *completed;
        }
        Record::NameTaken {
            path,
            identity,
            seen,
        } => {
            let (identity, seen) = (*identity, *seen);
            let taken = Taken { identity, seen };
            journal_facts.taken.insert(path.into(), taken);
        }
        Record::KeepsBoth => journal_facts.keeps_both = true,
        Record::Answered { path, keep_both } => {
            let choice = if *keep_both {
                ConflictChoice::KeepBoth
            } else {
                ConflictChoice::Skip
            };
            journal_facts.answers.insert(path.into(), choice);
        }
        // The caller handles the header, the plan and the other journals.
        Record::Header { .. }
        | Record::Plan { .. }
        | Record::Continues { .. }
        | Record::Undoes { .. }
        | Record::Restored { .. }
        | Record::TakenOver { .. } => {}
    }
}

/// Keep one uncertain file, once per path: a record and a fresh finding for
/// the same name say it once.
fn push_uncertain(uncertain: &mut Vec<(PathBuf, String)>, path: PathBuf, reason: String) {
    if !uncertain.iter().any(|(seen, _)| *seen == path) {
        uncertain.push((path, reason));
    }
}

/// A step's state from its journalled facts. A completion record is the
/// stronger fact; a cancel ends the run, so it outranks an item failure.
fn step_state(step: &Step, fold: &StepFold) -> StepState {
    if step_completed(step, fold) {
        return StepState::Completed;
    }
    if fold.cancelled {
        return StepState::Cancelled;
    }
    if let Some(reason) = &fold.failed {
        return StepState::Failed(reason.clone());
    }
    StepState::Unwritten
}

/// Whether the journal records this step kind finished. `Copied` completes a
/// plain copy; a move's copy needs `Verified` too, because its whole point is
/// the proof the source deletion will lean on. (The brief's "Copied+Verified"
/// read literally would call every ordinary copied file incomplete: the engine
/// journals `Verified` only when the step demands confirmation.)
fn step_completed(step: &Step, fold: &StepFold) -> bool {
    match step {
        Step::CopyFile { verify, .. } => fold.copied && (!*verify || fold.verified),
        Step::Rename { .. } => fold.renamed,
        Step::Replace { .. } => fold.swap.placed.is_some(),
        Step::CreateDir { .. } => fold.folder_created.is_some() || fold.folder_merged.is_some(),
        Step::DeleteSource { .. } => fold.source_deleted,
        Step::RemoveDirIfEmpty { .. } => fold.dir_removed,
        Step::ApplyDirTimes { .. } => fold.dir_times_applied,
        Step::Recycle { .. } => fold.ticket.is_some(),
    }
}

/// Whether the plan's chained predecessor (an earlier rename whose `to` is
/// this step's `from`) is recorded done. `None` when the rename has no
/// predecessor: its `from` was a planned input, not another step's output.
fn rename_predecessor_done(steps: &[Step], folds: &[StepFold], index: usize) -> Option<bool> {
    let from = match &steps[index] {
        Step::Rename { from, .. } => from,
        _ => return None,
    };
    for (pos, step) in steps.iter().enumerate().take(index) {
        if let Step::Rename { to, .. } = step
            && to == from
        {
            return Some(folds[pos].renamed);
        }
    }
    None
}

/// Whether the disk still shows a rename that the journal calls done. It does not when the
/// entry is back at its old name, and in doubt the journal is right.
fn rename_stands(fs: &mut dyn Fs, steps: &[Step], folds: &[StepFold], index: usize) -> bool {
    let Step::Rename {
        from,
        source_identity,
        to,
        ..
    } = &steps[index]
    else {
        return true;
    };
    // The first half of a change of capitals is behind an entry that has the second.
    let on_from_here = (index + 1..steps.len()).find(|later| {
        folds[*later].renamed && matches!(&steps[*later], Step::Rename { from, .. } if from == to)
    });
    if on_from_here.is_some_and(|later| rename_stands(fs, steps, folds, later)) {
        return true;
    }
    let is_it = |info: &FileInfo| source_identity.is_none() || info.identity == *source_identity;
    if fs.stat(to).is_ok_and(|info| is_it(&info)) {
        // Most volumes find it by its old capitals too.
        let spelled = fs.final_path(to).ok();
        let spelled = spelled.as_deref().and_then(Path::file_name);
        let folded = |name: &std::ffi::OsStr| name.to_string_lossy().to_lowercase();
        return !spelled
            .zip(to.file_name())
            .is_some_and(|(spelled, wanted)| {
                spelled != wanted && folded(spelled) == folded(wanted)
            });
    }
    !fs.stat(from).is_ok_and(|info| is_it(&info))
}

/// Whether what has the name at `path` is what had it when the job was planned.
fn stands_as_planned(fs: &mut dyn Fs, path: &Path, taken: &BTreeMap<PathBuf, Taken>) -> bool {
    let Some(planned) = taken.get(path).map(|taken| taken.identity) else {
        return false;
    };
    // Without identities the name has to do.
    fs.stat(path)
        .is_ok_and(|info| planned.is_none() || info.identity.is_none() || info.identity == planned)
}

/// The verdict on a step whose name another file had before it could begin: the owner's,
/// or, with `by_an_earlier_step`, one this job put there. `None` when that is not so.
fn before_its_turn(
    fs: &mut dyn Fs,
    step: &Step,
    taken: &BTreeMap<PathBuf, Taken>,
    by_an_earlier_step: bool,
) -> Option<StepVerdict> {
    let path = step.primary_path();
    let taken = stands_as_planned(fs, path, taken) || by_an_earlier_step && fs.stat(path).is_ok();
    if !taken {
        return None;
    }
    let (source, planned) = match step {
        Step::CopyFile {
            source,
            source_identity,
            ..
        } => (source, *source_identity),
        // A rename that is done took its source along; the usual look finds that.
        Step::Rename {
            from,
            source_identity,
            ..
        } if fs.stat(from).is_ok() => (from, *source_identity),
        Step::CreateDir { .. } => return Some(StepVerdict::NotStarted),
        _ => return None,
    };
    Some(restart_source_check(fs, source, planned).unwrap_or(StepVerdict::NotStarted))
}

/// Classify an unfinished step against the live filesystem.
fn classify_step(
    fs: &mut dyn Fs,
    step: &Step,
    fold: &StepFold,
    paired_copy_destination: Option<&Path>,
    predecessor_done: Option<bool>,
    proven: &mut Option<Vec<u8>>,
) -> StepVerdict {
    match step {
        Step::CopyFile {
            source,
            source_identity,
            destination,
            ..
        } => classify_copy(fs, source, *source_identity, destination, fold, proven),
        Step::Rename {
            from,
            source_identity,
            to,
            ..
        } => classify_rename(fs, from, *source_identity, to, predecessor_done),
        Step::CreateDir { path, .. } => classify_folder_path(fs, path),
        Step::ApplyDirTimes { path, times, attrs } => classify_dir_times(fs, path, *times, *attrs),
        Step::DeleteSource {
            source,
            source_identity,
        } => classify_delete_source(fs, source, *source_identity, fold, paired_copy_destination),
        Step::RemoveDirIfEmpty { path, .. } => classify_remove_dir(fs, path),
        // Whatever it has not done yet, it looks at the disk before it does it.
        Step::Replace { .. } => StepVerdict::NotStarted,
        Step::Recycle {
            source,
            source_identity,
            ..
        } => {
            super::recycle::classify(
                fs,
                source,
                *source_identity,
                fold.recycle_open.is_some(),
                &fold.ticket,
            )
            .0
        }
    }
}

/// The paired copy of a `DeleteSource` step, if the plan has
/// one before it: the nearest preceding `CopyFile` with the same source (the
/// mirror of the runner's own pairing rule).
fn paired_copy_index(steps: &[Step], index: usize) -> Option<usize> {
    let Step::DeleteSource { source, .. } = &steps[index] else {
        return None;
    };
    let copy = steps[..index]
        .iter()
        .rposition(|step| matches!(step, Step::CopyFile { .. }))?;
    matches!(&steps[copy], Step::CopyFile { source: copied, .. } if copied == source)
        .then_some(copy)
}

/// A folder-named step (CreateDir, ApplyDirTimes) reads the same tree facts:
/// the folder being there means the step's goal state holds, a file means the
/// name was taken by something reconciliation cannot judge, absence means the
/// step simply has not run.
fn classify_folder_path(fs: &mut dyn Fs, path: &Path) -> StepVerdict {
    match fs.stat(path) {
        Ok(info) if info.is_dir() => StepVerdict::Completed,
        Ok(_) => StepVerdict::Uncertain {
            reason: "a file took the folder's name".to_string(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => StepVerdict::NotStarted,
        Err(error) => StepVerdict::Uncertain {
            reason: format!("the folder could not be inspected: {error}"),
        },
    }
}

/// An ApplyDirTimes step: the goal state is the times and attributes themselves,
/// so the folder being there is not enough — the recorded ones are compared
/// against the live ones. A folder whose times were applied but whose line
/// was lost to the crash classifies as complete just the same.
fn classify_dir_times(fs: &mut dyn Fs, path: &Path, times: Times, attrs: Attrs) -> StepVerdict {
    match fs.stat(path) {
        Ok(info) if info.is_dir() => {
            if info.times == times && info.attrs.only(Attrs::KEPT_BY_FOLDERS) == attrs {
                StepVerdict::Completed
            } else {
                StepVerdict::NotStarted
            }
        }
        Ok(_) => StepVerdict::Uncertain {
            reason: "a file took the folder's name".to_string(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => StepVerdict::NotStarted,
        Err(error) => StepVerdict::Uncertain {
            reason: format!("the folder could not be inspected: {error}"),
        },
    }
}

/// A RemoveDirIfEmpty step: the folder gone means the removal happened (its
/// line may have been lost); the folder still there means resume re-attempts
/// the empty removal and reports honestly if it is not empty.
fn classify_remove_dir(fs: &mut dyn Fs, path: &Path) -> StepVerdict {
    match fs.stat(path) {
        Ok(info) if info.is_dir() => StepVerdict::NotStarted,
        Ok(_) => StepVerdict::Uncertain {
            reason: "a file took the source folder's name".to_string(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => StepVerdict::Completed,
        Err(error) => StepVerdict::Uncertain {
            reason: format!("the source folder could not be inspected: {error}"),
        },
    }
}

/// A Rename step reads the tree, not the journal: the target carrying the
/// step's source identity proves the rename executed and its line was lost;
/// anything else at the target is someone else's.
fn classify_rename(
    fs: &mut dyn Fs,
    from: &Path,
    planned: Option<FileIdentity>,
    to: &Path,
    predecessor_done: Option<bool>,
) -> StepVerdict {
    match fs.stat(to) {
        Ok(info) => match (planned, info.identity) {
            (Some(planned), Some(actual)) if actual == planned => {
                // The entry at `to` carries the planned identity — but on a
                // volume that answers names case-insensitively, `from` may
                // still be that SAME entry under its original name: nothing
                // has happened, and `to` merely resolves to the source. The
                // rename executed only when the source's name is free.
                if let Ok(from_info) = fs.stat(from) {
                    if from_info.identity.is_some() && from_info.identity == info.identity {
                        return StepVerdict::NotStarted;
                    }
                    // A different entry took the source's name while ours
                    // stands at the target: reconciliation cannot judge who
                    // moved what. Keep both and ask.
                    return StepVerdict::Uncertain {
                        reason: "the source's name is occupied by another file".to_string(),
                    };
                }
                // `from` is free. A chained rename (a case-only rename's
                // second hop) may only claim survivorship when its
                // predecessor is accounted done: an entry that never reached
                // `from` cannot have been renamed from it, however much the
                // target's identity matches.
                if predecessor_done == Some(false) {
                    return StepVerdict::NotStarted;
                }
                StepVerdict::CompleteSurvivor
            }
            (Some(_), Some(_)) => StepVerdict::Foreign,
            // The plan recorded no identity, or this volume cannot compare
            // identities: the target's ownership cannot be established.
            _ => StepVerdict::Uncertain {
                reason: "the rename target's ownership cannot be established on this volume"
                    .to_string(),
            },
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => match fs.stat(from) {
            Ok(_) => StepVerdict::NotStarted,
            Err(error) if error.kind() == io::ErrorKind::NotFound => StepVerdict::SourceChanged {
                reason: "the renamed source and its target are both gone".to_string(),
            },
            // The source's name answers oddly rather than with a clean
            // absence: resume re-checks it and reports honestly.
            Err(_) => StepVerdict::NotStarted,
        },
        Err(error) => StepVerdict::Uncertain {
            reason: format!("the rename target could not be inspected: {error}"),
        },
    }
}

/// A DeleteSource step is governed by its flushed `DeleteIntent`: it is the
/// journalled permission to delete, and it describes the file it held, so its
/// identity and fingerprint are what the live source must still match.
fn classify_delete_source(
    fs: &mut dyn Fs,
    planned_source: &Path,
    planned_identity: Option<FileIdentity>,
    fold: &StepFold,
    verified_copy: Option<&Path>,
) -> StepVerdict {
    let Some(intent) = &fold.delete_intent else {
        // No flushed permission: nothing of this step has happened, and a
        // source that is gone without one is a loss to ask about, never to
        // assume.
        return match fs.stat(planned_source) {
            Ok(info) => {
                if let (Some(planned), Some(actual)) = (planned_identity, info.identity)
                    && planned != actual
                {
                    StepVerdict::SourceChanged {
                        reason: "the source changed since the plan".to_string(),
                    }
                } else if let Some(copy_destination) = verified_copy
                    && let (Ok(source_fp), Ok(copy_fp)) = (
                        fs.fingerprint(planned_source),
                        fs.fingerprint(copy_destination),
                    )
                    && source_fp != copy_fp
                {
                    // A verified copy stands at the destination: it is the
                    // proof this deletion would consume. A source that no
                    // longer matches it changed after the copy was verified
                    // (gate 9) — the ask applies, never a deletion.
                    StepVerdict::SourceChanged {
                        reason: "the source changed after its copy was verified".to_string(),
                    }
                } else {
                    StepVerdict::NotStarted
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => StepVerdict::SourceChanged {
                reason: "the source is gone and no journalled permission records its deletion"
                    .to_string(),
            },
            Err(error) => StepVerdict::Uncertain {
                reason: format!("the source could not be inspected: {error}"),
            },
        };
    };
    match fs.stat(&intent.source) {
        Ok(info) => {
            if let (Some(actual), Some(recorded)) = (info.identity, intent.identity)
                && actual != recorded
            {
                return StepVerdict::SourceChanged {
                    reason: "the source at the recorded path is no longer the file the deletion \
                             intent describes"
                        .to_string(),
                };
            }
            match fs.fingerprint(&intent.source) {
                Ok(actual) if actual.0 == intent.fingerprint => StepVerdict::SourceDeletePending,
                Ok(_) => StepVerdict::SourceChanged {
                    reason: "the source's contents changed after the deletion intent was recorded"
                        .to_string(),
                },
                Err(error) => StepVerdict::Uncertain {
                    reason: format!("the source could not be read: {error}"),
                },
            }
        }
        // Already gone: the flushed intent authorized exactly this deletion.
        Err(error) if error.kind() == io::ErrorKind::NotFound => StepVerdict::Completed,
        Err(error) => StepVerdict::Uncertain {
            reason: format!("the source could not be inspected: {error}"),
        },
    }
}

/// A CopyFile step is the reconciliation table's heart: ownership by recorded
/// identity first, content against the live source second, size never.
fn classify_copy(
    fs: &mut dyn Fs,
    source: &Path,
    planned_source: Option<FileIdentity>,
    destination: &Path,
    fold: &StepFold,
    proven: &mut Option<Vec<u8>>,
) -> StepVerdict {
    let info = match fs.stat(destination) {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Nothing at the name: resume may restart the copy — unless the
            // source cannot be copied from, which turns the ask.
            return match restart_source_check(fs, source, planned_source) {
                Some(ask) => ask,
                None => StepVerdict::NotStarted,
            };
        }
        Err(error) => {
            return StepVerdict::Uncertain {
                reason: format!("the destination could not be inspected: {error}"),
            };
        }
    };
    if info.is_dir() {
        return StepVerdict::Uncertain {
            reason: "a folder took the destination name".to_string(),
        };
    }
    if leads_to_source(fs, destination, info.identity, source, planned_source) {
        return the_source_itself();
    }
    match fold.dest_identity {
        Some(recorded) => match info.identity {
            Some(actual) if actual == recorded => {
                // The file began as ours, and resume redoes the copy even when the
                // content looks complete. Redoing it needs the source, so a missing
                // or changed one turns the ask.
                match restart_source_check(fs, source, planned_source) {
                    Some(ask) => ask,
                    None => redo_if_untouched(fs, source, destination),
                }
            }
            // Someone else's file took the name: leave it untouched.
            Some(_) => StepVerdict::Foreign,
            // The volume cannot answer identity queries: a recorded id that
            // cannot be re-read proves nothing, and the file is kept and
            // reported, never deleted on metadata alone.
            None => StepVerdict::Uncertain {
                reason: "the destination's identity cannot be compared on this volume".to_string(),
            },
        },
        None => {
            // No DestIdentity: the copy never began, or a power cut took the line,
            // or the volume has no identities. Whatever sits at the name may be
            // anybody's. With the source's whole content it will do as this
            // step's result, if the owner says so.
            let src_info = match fs.stat(source) {
                Ok(info) => info,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return StepVerdict::SourceChanged {
                        reason: "source missing".to_string(),
                    };
                }
                Err(_) => {
                    return StepVerdict::Uncertain {
                        reason: "the source could not be inspected".to_string(),
                    };
                }
            };
            if let (Some(planned), Some(actual)) = (planned_source, src_info.identity)
                && planned != actual
            {
                return StepVerdict::SourceChanged {
                    reason: "the source changed since the plan".to_string(),
                };
            }
            let dest_fp = match fs.fingerprint(destination) {
                Ok(fp) => fp,
                Err(_) => {
                    return StepVerdict::Uncertain {
                        reason: "the destination could not be read".to_string(),
                    };
                }
            };
            let src_fp = match fs.fingerprint(source) {
                Ok(fp) => fp,
                Err(_) => {
                    return StepVerdict::Uncertain {
                        reason: "the source could not be read".to_string(),
                    };
                }
            };
            if dest_fp == src_fp {
                *proven = Some(dest_fp.0);
                StepVerdict::CompleteSurvivor
            } else {
                StepVerdict::Uncertain {
                    reason: "the destination's contents do not match the source; its size is not \
                             proof of completeness"
                        .to_string(),
                }
            }
        }
    }
}

/// A copy step whose completion the journal records: the line is trusted
/// only while the world still agrees with it. The content the `Copied` line
/// recorded is re-proven against the live file — a power cut collapses
/// unflushed copy content while the line stays durable — and ownership by
/// the recorded identity decides what a mismatch means.
fn classify_completed_copy(fs: &mut dyn Fs, step: &Step, fold: &StepFold) -> StepVerdict {
    let Step::CopyFile {
        source,
        source_identity,
        destination,
        ..
    } = step
    else {
        return StepVerdict::Completed;
    };
    let Some(recorded) = &fold.copied_fingerprint else {
        return StepVerdict::Completed;
    };
    let info = match fs.stat(destination) {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // The name is gone: what the line recorded is not there to
            // accept. Restart the copy — unless the source cannot be
            // copied from, which turns the ask.
            return match restart_source_check(fs, source, *source_identity) {
                Some(ask) => ask,
                None => StepVerdict::NotStarted,
            };
        }
        Err(error) => {
            return StepVerdict::Uncertain {
                reason: format!("the destination could not be inspected: {error}"),
            };
        }
    };
    if info.is_dir() {
        return StepVerdict::Uncertain {
            reason: "a folder took the destination name".to_string(),
        };
    }
    let live = match fs.fingerprint(destination) {
        Ok(live) => live,
        Err(error) => {
            return StepVerdict::Uncertain {
                reason: format!("the copied content could not be read back: {error}"),
            };
        }
    };
    if leads_to_source(fs, destination, info.identity, source, *source_identity) {
        return the_source_itself();
    }
    if live.0 == *recorded {
        // The content the line recorded is still there: the step is done.
        return StepVerdict::Completed;
    }
    // The bytes differ from what the line recorded. The recorded identity says the
    // file began as ours, not that nobody has worked in it since: a finished copy
    // carries its source's modified date, a power cut keeps that date, and an edit
    // moves it. Only the untouched one is ours to redo.
    match (fold.dest_identity, info.identity) {
        (Some(recorded_identity), Some(actual)) if actual == recorded_identity => {
            let still_dated_as_copied = fs.stat(source).map(|source| {
                source.times.modified.abs_diff(info.times.modified) <= TIME_TOLERANCE_SECS
            });
            if let Ok(false) = still_dated_as_copied {
                return StepVerdict::Uncertain {
                    reason: "the copy was changed after it finished; kept as it is".to_string(),
                };
            }
            match restart_source_check(fs, source, *source_identity) {
                Some(ask) => ask,
                None => redo_if_untouched(fs, source, destination),
            }
        }
        _ => StepVerdict::Uncertain {
            reason: "the copied content no longer matches its completion line, and its \
                     ownership cannot be re-established"
                .to_string(),
        },
    }
}

/// Whether the destination is the source seen through a link that took the place of one of
/// their folders. It has the content of a finished copy and is none.
fn leads_to_source(
    fs: &mut dyn Fs,
    destination: &Path,
    identity: Option<FileIdentity>,
    source: &Path,
    planned_source: Option<FileIdentity>,
) -> bool {
    same_file(fs, (destination, identity), (source, planned_source)).unwrap_or(false)
}

fn the_source_itself() -> StepVerdict {
    StepVerdict::Uncertain {
        reason: "the destination leads to the source itself now, so there is no copy".to_string(),
    }
}

/// A copy that began as ours is ours to redo only while everything in it is also in
/// the source: what the owner did to it since is in no other place.
fn redo_if_untouched(fs: &mut dyn Fs, source: &Path, destination: &Path) -> StepVerdict {
    match fs.adds_nothing(destination, source) {
        Ok(true) => StepVerdict::OursIncomplete,
        Ok(false) => StepVerdict::Uncertain {
            reason: "the unfinished copy holds something its source does not; kept as it is"
                .to_string(),
        },
        Err(error) => StepVerdict::Uncertain {
            reason: format!("the unfinished copy could not be compared with its source: {error}"),
        },
    }
}

/// The source check a re-copy needs. Resume runs the copy step again, so a
/// source that is missing or no longer the planned file turns the ask (the
/// table's "source missing or changed: keep the destination and ask") instead
/// of pointing resume at a copy it cannot perform. `None` keeps the caller's
/// verdict.
fn restart_source_check(
    fs: &mut dyn Fs,
    source: &Path,
    planned: Option<FileIdentity>,
) -> Option<StepVerdict> {
    match fs.stat(source) {
        Ok(info) => {
            if let (Some(planned), Some(actual)) = (planned, info.identity)
                && planned != actual
            {
                return Some(StepVerdict::SourceChanged {
                    reason: "the source changed since the plan".to_string(),
                });
            }
            None
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(StepVerdict::SourceChanged {
            reason: "source missing".to_string(),
        }),
        // The name answers oddly rather than with a clean absence: leave the
        // verdict; resume's own revalidation reports the details.
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::fake::FakeFs;
    use crate::ops::fs::NTFS;
    use crate::ops::fs::Times;
    use crate::ops::journal::JournalWriter;
    use crate::ops::plan::{Decisions, Request};
    use crate::ops::run::{Engine, RunAll};
    use std::time::Instant;

    const JOURNAL: &str = "C:/run.journal";

    fn t0() -> Instant {
        Instant::now()
    }

    fn journal_path() -> PathBuf {
        PathBuf::from(JOURNAL)
    }

    /// Two NTFS volumes: a source file on C:, a destination directory on D:.
    fn fixture() -> FakeFs {
        let mut fake = FakeFs::new();
        fake.mount("C:", NTFS, 1_000_000_000);
        fake.mount("D:", NTFS, 1_000_000_000);
        fake.create_dir("C:/src");
        fake.create_dir("D:/dst");
        fake.write_file("C:/src/a.txt", b"alpha".to_vec());
        fake
    }

    /// The plain-copy step every fixture plans: C:/src/a.txt -> D:/dst/a.txt.
    fn copy_step() -> Step {
        Step::CopyFile {
            source: PathBuf::from("C:/src/a.txt"),
            source_identity: None,
            destination: PathBuf::from("D:/dst/a.txt"),
            parent_identity: None,
            size: 5,
            verify: false,
        }
    }

    fn identity_of(fake: &mut FakeFs, path: &str) -> FileIdentity {
        fake.stat(Path::new(path)).unwrap().identity.unwrap()
    }

    /// Write a journal the way the engine's writer does (every line durable),
    /// then drop the process: pending lines lost, the lock released, holds
    /// dead. The fixture files survive (they were written durably).
    fn write_journal(fake: &mut FakeFs, kind: OpKind, steps: &[Step], records: &[Record]) {
        let path = journal_path();
        let mut writer =
            JournalWriter::create(fake, &path, kind, &[], steps).expect("journal opens");
        for record in records {
            writer.write_now(fake, record).expect("record written");
        }
        fake.crash();
        fake.disarm();
    }

    /// Rename one file within C:'s root.
    fn rename_fixture() -> FakeFs {
        let mut fake = FakeFs::new();
        fake.mount("C:", NTFS, 1_000_000_000);
        fake.write_file("C:/a.txt", b"alpha".to_vec());
        fake
    }

    /// A cross-volume move of one file: the plan is CopyFile(verify) then
    /// DeleteSource, the flow whose crash points the delete tests sweep.
    fn move_fixture() -> FakeFs {
        let mut fake = FakeFs::new();
        fake.mount("C:", NTFS, 1_000_000_000);
        fake.mount("D:", NTFS, 1_000_000_000);
        fake.create_dir("C:/src");
        fake.create_dir("D:/dst");
        fake.write_file("C:/src/a.txt", b"alpha".to_vec());
        fake
    }

    fn move_request() -> Request {
        Request::Move {
            sources: vec![PathBuf::from("C:/src/a.txt")],
            destination_dir: PathBuf::from("D:/dst"),
        }
    }

    fn run_move(fake: &mut FakeFs) {
        let mut engine = Engine::new(fake);
        let _outcome = engine.execute_request(
            &move_request(),
            &Decisions::default(),
            &journal_path(),
            t0(),
            &mut RunAll,
        );
    }

    /// A two-file copy, for the torn-tail sweep.
    fn run_two_file_copy(fake: &mut FakeFs) {
        let mut engine = Engine::new(fake);
        let request = Request::Copy {
            sources: vec![PathBuf::from("C:/src/a.txt"), PathBuf::from("C:/src/b.txt")],
            destination_dir: PathBuf::from("D:/dst"),
        };
        let _outcome = engine.execute_request(
            &request,
            &Decisions::default(),
            &journal_path(),
            t0(),
            &mut RunAll,
        );
    }

    /// One checksummed journal line, built by hand so tests can write records
    /// no current writer emits (an unknown kind, a header without a plan).
    /// Mirrors journal.rs's FNV-1a line checksum exactly.
    fn hand_line(seq: u64, kind: &str, payload: &str) -> Vec<u8> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in seq.to_le_bytes().iter().chain(kind.as_bytes()) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for byte in payload.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("MDFILE1 {} {:016x} {} {}\n", seq, hash, kind, payload).into_bytes()
    }

    /// A journal worth reconciling carefully: an ours-partial copy, a
    /// foreign intruder, and a source deletion nothing journalled.
    fn rich_fixture() -> FakeFs {
        let mut fake = fixture();
        fake.write_file("C:/src/b.txt", b"beta".to_vec());
        fake.write_file("D:/dst/a.txt", b"alph".to_vec()); // ours, incomplete
        let ours_a = identity_of(&mut fake, "D:/dst/a.txt");
        fake.write_file("D:/dst/b.txt", b"ours".to_vec());
        let ours_b = identity_of(&mut fake, "D:/dst/b.txt");
        fake.replace_file("D:/dst/b.txt", b"theirs".to_vec()); // a different file took the name
        let steps = vec![
            copy_step(),
            Step::CopyFile {
                source: PathBuf::from("C:/src/b.txt"),
                source_identity: None,
                destination: PathBuf::from("D:/dst/b.txt"),
                parent_identity: None,
                size: 4,
                verify: false,
            },
            Step::DeleteSource {
                source: PathBuf::from("C:/src/a.txt"),
                source_identity: None,
            },
        ];
        write_journal(
            &mut fake,
            OpKind::Move,
            &steps,
            &[
                Record::DestIdentity {
                    step: 0,
                    identity: ours_a,
                },
                Record::DestIdentity {
                    step: 1,
                    identity: ours_b,
                },
            ],
        );
        fake
    }

    #[test]
    fn a_journalled_copy_is_completed() {
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alpha".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        let fingerprint = fake.fingerprint(Path::new("D:/dst/a.txt")).unwrap();
        let steps = vec![copy_step()];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[
                Record::DestIdentity { step: 0, identity },
                Record::Copied {
                    step: 0,
                    size: 5,
                    fingerprint: fingerprint.0,
                },
                Record::Done { completed: true },
            ],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.kind, OpKind::Copy);
        assert_eq!(report.end, JournalEnd::Complete);
        assert!(report.done_recorded && report.done_completed);
        assert_eq!(report.plan, steps);
        assert_eq!(report.steps.len(), 1);
        assert_eq!(report.steps[0].state, StepState::Completed);
        assert_eq!(report.steps[0].verdict, StepVerdict::Completed);
        assert_eq!(report.steps[0].dest_identity, Some(identity));
    }

    #[test]
    fn an_absent_destination_with_a_live_source_is_not_started() {
        let mut fake = fixture();
        let steps = vec![copy_step()];
        write_journal(&mut fake, OpKind::Copy, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert!(!report.done_recorded && !report.done_completed);
        assert_eq!(report.steps[0].state, StepState::Unwritten);
        assert_eq!(report.steps[0].verdict, StepVerdict::NotStarted);
        assert_eq!(report.steps[0].dest_identity, None);
    }

    #[test]
    fn a_matching_destination_identity_is_ours_incomplete() {
        // The fake cannot show a half-written file (a crash collapses cached
        // content), so the partial is modelled at the level reconciliation
        // reasons about: a file at the destination whose identity is the
        // recorded one, with content that does not match the source.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alph".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        let steps = vec![copy_step()];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[Record::DestIdentity { step: 0, identity }],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::OursIncomplete);
        // Resume re-proves ownership against exactly this identity.
        assert_eq!(report.steps[0].dest_identity, Some(identity));
    }

    #[test]
    fn ownership_wins_over_a_matching_content() {
        // The destination is ours by identity AND its content matches the
        // source: still OursIncomplete (resume redoes the copy), never a
        // survivor claim.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alpha".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        let steps = vec![copy_step()];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[Record::DestIdentity { step: 0, identity }],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::OursIncomplete);
        assert!(report.uncertain.is_empty());
    }

    #[test]
    fn content_matching_the_source_without_an_identity_is_a_survivor() {
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alpha".to_vec());
        let planned = identity_of(&mut fake, "C:/src/a.txt");
        let mut step = copy_step();
        if let Step::CopyFile {
            source_identity, ..
        } = &mut step
        {
            *source_identity = Some(planned);
        }
        write_journal(&mut fake, OpKind::Copy, &[step], &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::CompleteSurvivor);
        assert_eq!(report.steps[0].dest_identity, None);
    }

    #[test]
    fn a_matching_size_is_never_proof_of_completeness() {
        // Same size as the plan says, different bytes: the destination is
        // kept and reported, never called a survivor.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"omega".to_vec());
        let planned = identity_of(&mut fake, "C:/src/a.txt");
        let mut step = copy_step();
        if let Step::CopyFile {
            source_identity, ..
        } = &mut step
        {
            *source_identity = Some(planned);
        }
        write_journal(&mut fake, OpKind::Copy, &[step], &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        match &report.steps[0].verdict {
            StepVerdict::Uncertain { reason } => {
                assert!(reason.contains("size is not proof"), "{reason}");
            }
            other => panic!("size must not prove completeness, got {other:?}"),
        }
        assert_eq!(
            report.uncertain,
            vec![(
                PathBuf::from("D:/dst/a.txt"),
                "the destination's contents do not match the source; its size is not proof of \
                 completeness"
                    .to_string()
            )]
        );
    }

    #[test]
    fn a_different_identity_at_the_destination_is_foreign() {
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"ours".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        // Someone else's file took the name after the crash: a new inode.
        fake.replace_file("D:/dst/a.txt", b"theirs".to_vec());
        let steps = vec![copy_step()];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[Record::DestIdentity { step: 0, identity }],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::Foreign);
        assert_eq!(report.steps[0].dest_identity, Some(identity));
        assert!(report.uncertain.is_empty());
    }

    #[test]
    fn a_survivor_without_its_source_asks_instead() {
        // The destination matches the source's content, but the source is
        // gone: the match cannot be re-proven against anything, so the table
        // says keep the destination and ask.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alpha".to_vec());
        let planned = identity_of(&mut fake, "C:/src/a.txt");
        let hold = fake.hold(Path::new("C:/src/a.txt")).unwrap();
        fake.remove_via(&hold).unwrap();
        let mut step = copy_step();
        if let Step::CopyFile {
            source_identity, ..
        } = &mut step
        {
            *source_identity = Some(planned);
        }
        write_journal(&mut fake, OpKind::Copy, &[step], &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        match &report.steps[0].verdict {
            StepVerdict::SourceChanged { reason } => {
                assert!(reason.contains("missing"), "{reason}");
            }
            other => panic!("a lost source must ask, got {other:?}"),
        }
    }

    #[test]
    fn a_changed_source_turns_the_ask_even_for_our_own_partial() {
        // The partial is ours by identity, but the source was replaced by a
        // different file since the plan: resume cannot re-copy, so the
        // verdict asks rather than claims ours.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alph".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        let planned = identity_of(&mut fake, "C:/src/a.txt");
        fake.replace_file("C:/src/a.txt", b"new source".to_vec());
        let mut step = copy_step();
        if let Step::CopyFile {
            source_identity, ..
        } = &mut step
        {
            *source_identity = Some(planned);
        }
        write_journal(
            &mut fake,
            OpKind::Copy,
            &[step],
            &[Record::DestIdentity { step: 0, identity }],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        match &report.steps[0].verdict {
            StepVerdict::SourceChanged { reason } => {
                assert!(reason.contains("changed"), "{reason}");
            }
            other => panic!("a changed source must ask, got {other:?}"),
        }
    }

    #[test]
    fn a_move_copy_without_its_verified_line_is_ours_incomplete() {
        // `Copied` completes a plain copy, but a move's copy needs `Verified`
        // before its step is complete: the deletion leans on that proof.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alpha".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        let fingerprint = fake.fingerprint(Path::new("D:/dst/a.txt")).unwrap();
        let steps = vec![
            Step::CopyFile {
                source: PathBuf::from("C:/src/a.txt"),
                source_identity: None,
                destination: PathBuf::from("D:/dst/a.txt"),
                parent_identity: None,
                size: 5,
                verify: true,
            },
            Step::DeleteSource {
                source: PathBuf::from("C:/src/a.txt"),
                source_identity: None,
            },
        ];
        write_journal(
            &mut fake,
            OpKind::Move,
            &steps,
            &[
                Record::DestIdentity { step: 0, identity },
                Record::Copied {
                    step: 0,
                    size: 5,
                    fingerprint: fingerprint.0,
                },
            ],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].state, StepState::Unwritten);
        assert_eq!(report.steps[0].verdict, StepVerdict::OursIncomplete);
        assert_eq!(report.steps[0].dest_identity, Some(identity));
    }

    #[test]
    fn a_flushed_delete_intent_with_the_source_present_waits() {
        // Sweep the failure points of a real engine move for the one that
        // lands between the flushed DeleteIntent and the removal: the intent
        // is durable, the source is still there, the deletion awaits resume.
        for n in 1..=60 {
            let mut fake = move_fixture();
            let planned_identity = identity_of(&mut fake, "C:/src/a.txt");
            let planned_fp = fake.fingerprint(Path::new("C:/src/a.txt")).unwrap().0;
            fake.fail_at(n);
            run_move(&mut fake);
            fake.crash(); // the process died; drop whatever the run left pending
            fake.disarm(); // the fresh process the crash model simulates
            let Ok((entries, end)) = read_journal_checked(&mut fake, &journal_path()) else {
                continue;
            };
            let intent = entries
                .iter()
                .any(|entry| matches!(entry.record, Record::DeleteIntent { .. }));
            let deleted = entries
                .iter()
                .any(|entry| matches!(entry.record, Record::SourceDeleted { .. }));
            let source_there = fake.stat(Path::new("C:/src/a.txt")).is_ok();
            if intent && !deleted && source_there {
                assert_eq!(end, JournalEnd::Complete);
                let report = reconcile(&mut fake, &journal_path()).unwrap();
                assert_eq!(report.steps[0].state, StepState::Completed);
                assert_eq!(report.steps[0].verdict, StepVerdict::Completed);
                assert!(matches!(report.steps[1].state, StepState::Failed(_)));
                assert_eq!(report.steps[1].verdict, StepVerdict::SourceDeletePending);
                let record = report
                    .delete_intents
                    .get(&1)
                    .expect("the intent is carried");
                assert_eq!(record.source, PathBuf::from("C:/src/a.txt"));
                assert_eq!(record.identity, Some(planned_identity));
                assert_eq!(record.fingerprint, planned_fp);
                return;
            }
        }
        panic!("no failure point produced a flushed intent with the source present");
    }

    #[test]
    fn a_flushed_delete_intent_with_the_source_gone_is_completed() {
        // The crash lands between the flushed intent and the removal's
        // record: the source is already gone, and the flushed intent
        // authorizes exactly that. The intent still rides in delete_intents.
        for n in 1..=60 {
            let mut fake = move_fixture();
            let planned_identity = identity_of(&mut fake, "C:/src/a.txt");
            let planned_fp = fake.fingerprint(Path::new("C:/src/a.txt")).unwrap().0;
            fake.crash_at(n);
            run_move(&mut fake);
            fake.crash();
            fake.disarm(); // the fresh process the crash model simulates
            let Ok((entries, end)) = read_journal_checked(&mut fake, &journal_path()) else {
                continue;
            };
            let intent = entries
                .iter()
                .any(|entry| matches!(entry.record, Record::DeleteIntent { .. }));
            let deleted = entries
                .iter()
                .any(|entry| matches!(entry.record, Record::SourceDeleted { .. }));
            let source_there = fake.stat(Path::new("C:/src/a.txt")).is_ok();
            if intent && !deleted && !source_there {
                assert_eq!(end, JournalEnd::Complete);
                let report = reconcile(&mut fake, &journal_path()).unwrap();
                assert_eq!(report.steps[1].state, StepState::Unwritten);
                assert_eq!(report.steps[1].verdict, StepVerdict::Completed);
                let record = report
                    .delete_intents
                    .get(&1)
                    .expect("the intent is carried");
                assert_eq!(record.identity, Some(planned_identity));
                assert_eq!(record.fingerprint, planned_fp);
                return;
            }
        }
        panic!("no crash point produced a flushed intent with the source gone");
    }

    #[test]
    fn a_rename_with_a_lost_line_is_a_complete_survivor() {
        // Sweep the crash points of a real engine rename for the one that
        // lands between the rename call and its journal append: the rename
        // executed, its line is lost, the identity proves it done.
        for n in 1..=60 {
            let mut fake = rename_fixture();
            fake.crash_at(n);
            let mut engine = Engine::new(&mut fake);
            let request = Request::Rename {
                path: PathBuf::from("C:/a.txt"),
                new_name: "b.txt".to_string(),
            };
            let _outcome = engine.execute_request(
                &request,
                &Decisions::default(),
                &journal_path(),
                t0(),
                &mut RunAll,
            );
            fake.crash();
            fake.disarm(); // the fresh process the crash model simulates
            let Ok((entries, _)) = read_journal_checked(&mut fake, &journal_path()) else {
                continue;
            };
            let renamed = entries
                .iter()
                .any(|entry| matches!(entry.record, Record::Renamed { .. }));
            let target_there = fake.stat(Path::new("C:/b.txt")).is_ok();
            let source_there = fake.stat(Path::new("C:/a.txt")).is_ok();
            if !renamed && target_there && !source_there {
                let report = reconcile(&mut fake, &journal_path()).unwrap();
                assert_eq!(report.kind, OpKind::Rename);
                assert_eq!(report.steps[0].state, StepState::Unwritten);
                assert_eq!(report.steps[0].verdict, StepVerdict::CompleteSurvivor);
                return;
            }
        }
        panic!("no crash point left the rename done with its line lost");
    }

    #[test]
    fn a_torn_tail_classifies_from_the_valid_prefix() {
        // A two-file copy, crashed at the point where both copies' records
        // are durable; then the tail is torn. The first copy's `Copied` is in
        // the valid prefix, but its cached bytes collapsed in the crash, so
        // the prefix alone does not make it complete: ours, to redo. The
        // second copy's `Copied` is lost to the tear entirely and its disk
        // state decides (the identity record survived: ours too).
        for n in 1..=90 {
            let mut fake = fixture();
            fake.write_file("C:/src/b.txt", b"beta".to_vec());
            // The process dies, the journal gets to the disk and the copies do not.
            fake.kill_at(n);
            run_two_file_copy(&mut fake);
            fake.disarm(); // the fresh process the crash model simulates
            if fake.journal_claim(&journal_path()).is_err() {
                continue;
            }
            fake.journal_flush(&journal_path()).expect("the lines land");
            fake.crash();
            fake.disarm();
            let Ok((entries, _)) = read_journal_checked(&mut fake, &journal_path()) else {
                continue;
            };
            let has = |pattern: &dyn Fn(&Record) -> bool| {
                entries.iter().any(|entry| pattern(&entry.record))
            };
            let copied = |step: usize| {
                has(&|record| matches!(record, Record::Copied { step: s, .. } if *s == step))
            };
            let dest_identity_recorded =
                has(&|record| matches!(record, Record::DestIdentity { step: 1, .. }));
            let done = has(&|record| matches!(record, Record::Done { .. }));
            if copied(0) && copied(1) && dest_identity_recorded && !done {
                fake.crash_torn_journal();
                let report = reconcile(&mut fake, &journal_path()).unwrap();
                assert_eq!(report.end, JournalEnd::TornTail);
                assert_eq!(report.steps[0].state, StepState::Completed);
                assert_eq!(
                    report.steps[0].verdict,
                    StepVerdict::OursIncomplete,
                    "the collapsed bytes turn the prefix's own copy into ours-to-redo"
                );
                assert_eq!(report.steps[1].state, StepState::Unwritten);
                assert_eq!(report.steps[1].verdict, StepVerdict::OursIncomplete);
                assert!(report.steps[0].dest_identity.is_some());
                assert!(report.steps[1].dest_identity.is_some());
                return;
            }
        }
        panic!("no crash point produced a torn journal with the first copy proven");
    }

    #[test]
    fn an_unknown_record_kind_refuses_recovery() {
        // A newer build wrote this journal: recovery must refuse to decide
        // from the prefix. No current writer can emit an unknown kind, so the
        // lines are built by hand with matching checksums.
        let mut fake = fixture();
        fake.journal_open(&journal_path()).unwrap();
        fake.journal_append(&journal_path(), &hand_line(1, "H", "{\"kind\":\"copy\"}"))
            .unwrap();
        fake.journal_append(&journal_path(), &hand_line(2, "Q9", "{\"future\":true}"))
            .unwrap();
        fake.journal_flush(&journal_path()).unwrap();
        fake.crash();
        fake.disarm();
        match reconcile(&mut fake, &journal_path()) {
            Err(RecoverError::UnknownRecord { seq, kind }) => {
                assert_eq!(seq, 2);
                assert_eq!(kind, "Q9");
            }
            other => panic!("expected UnknownRecord, got {other:?}"),
        }
    }

    #[test]
    fn missing_empty_or_headerless_journals_are_refused() {
        let mut fake = fixture();
        // Missing entirely.
        assert_eq!(
            reconcile(&mut fake, &journal_path()),
            Err(RecoverError::NoJournal)
        );
        // Opened but empty: the crash took the process before a line landed.
        fake.journal_open(&journal_path()).unwrap();
        fake.crash();
        fake.disarm();
        assert_eq!(
            reconcile(&mut fake, &journal_path()),
            Err(RecoverError::NoJournal)
        );
        // A header with nothing after it: no plan prefix to reconcile.
        fake.journal_open(&journal_path()).unwrap();
        fake.journal_append(&journal_path(), &hand_line(1, "H", "{\"kind\":\"copy\"}"))
            .unwrap();
        fake.journal_flush(&journal_path()).unwrap();
        fake.crash();
        fake.disarm();
        assert_eq!(
            reconcile(&mut fake, &journal_path()),
            Err(RecoverError::NoJournal)
        );
    }

    #[test]
    fn records_without_a_plan_are_malformed() {
        let mut fake = fixture();
        fake.journal_open(&journal_path()).unwrap();
        fake.journal_append(&journal_path(), &hand_line(1, "H", "{\"kind\":\"copy\"}"))
            .unwrap();
        fake.journal_append(
            &journal_path(),
            &hand_line(2, "C", "{\"step\":0,\"size\":5,\"fp\":\"aa\"}"),
        )
        .unwrap();
        fake.journal_flush(&journal_path()).unwrap();
        fake.crash();
        fake.disarm();
        assert!(matches!(
            reconcile(&mut fake, &journal_path()),
            Err(RecoverError::Malformed(_))
        ));
    }

    #[test]
    fn folder_steps_classify_from_the_tree() {
        let dir_step = |path: &str| Step::CreateDir {
            path: PathBuf::from(path),
            parent_identity: None,
        };
        let times_step = |path: &str| Step::ApplyDirTimes {
            path: PathBuf::from(path),
            attrs: Attrs::default(),
            times: Times {
                created: 100,
                modified: 200,
            },
        };

        // Created -> the ask for a NEW FOLDER whose creation the journal
        // cannot prove (the folder may be the crash's unjournalled work or
        // the user's own); a copy kind's folder steps, whose goal is a
        // merged folder, classify Completed; the times step's folder is
        // absent -> NotStarted.
        let mut fake = fixture();
        fake.create_dir("D:/dst/newdir");
        let steps = vec![dir_step("D:/dst/newdir"), times_step("D:/dst/gone")];
        write_journal(&mut fake, OpKind::NewFolder, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].state, StepState::Unwritten);
        assert!(matches!(
            report.steps[0].verdict,
            StepVerdict::Uncertain { .. }
        ));
        assert_eq!(report.steps[1].verdict, StepVerdict::NotStarted);
        let mut fake = fixture();
        fake.create_dir("D:/dst/newdir");
        let steps = vec![dir_step("D:/dst/newdir"), times_step("D:/dst/gone")];
        write_journal(&mut fake, OpKind::Copy, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::Completed);
        assert_eq!(report.steps[1].verdict, StepVerdict::NotStarted);

        // A file took the folder's name -> Uncertain.
        let mut fake = fixture();
        fake.write_file("D:/dst/newdir", b"usurper".to_vec());
        let steps = vec![dir_step("D:/dst/newdir")];
        write_journal(&mut fake, OpKind::NewFolder, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert!(matches!(
            report.steps[0].verdict,
            StepVerdict::Uncertain { .. }
        ));

        // The source folder still there -> NotStarted; gone -> Completed.
        let mut fake = fixture();
        fake.create_dir("C:/src/olddir");
        let steps = vec![Step::RemoveDirIfEmpty {
            path: PathBuf::from("C:/src/olddir"),
            times: Times::default(),
            attrs: Attrs::default(),
        }];
        write_journal(&mut fake, OpKind::Move, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::NotStarted);

        let mut fake = fixture();
        let steps = vec![Step::RemoveDirIfEmpty {
            path: PathBuf::from("C:/src/gone"),
            times: Times::default(),
            attrs: Attrs::default(),
        }];
        write_journal(&mut fake, OpKind::Move, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::Completed);
    }

    #[test]
    fn rename_steps_classify_from_the_tree() {
        let rename_step = |from: &str, to: &str, id: Option<FileIdentity>| Step::Rename {
            from: PathBuf::from(from),
            source_identity: id,
            to: PathBuf::from(to),
            parent_identity: None,
        };

        // Target absent, source present: resume may run the rename.
        let mut fake = rename_fixture();
        let planned = identity_of(&mut fake, "C:/a.txt");
        let steps = vec![rename_step("C:/a.txt", "C:/b.txt", Some(planned))];
        write_journal(&mut fake, OpKind::Rename, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::NotStarted);

        // Both gone: the run cannot know what happened to the entry; ask.
        let mut fake = rename_fixture();
        let planned = identity_of(&mut fake, "C:/a.txt");
        let hold = fake.hold(Path::new("C:/a.txt")).unwrap();
        fake.remove_via(&hold).unwrap();
        let steps = vec![rename_step("C:/a.txt", "C:/b.txt", Some(planned))];
        write_journal(&mut fake, OpKind::Rename, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        match &report.steps[0].verdict {
            StepVerdict::SourceChanged { reason } => {
                assert!(reason.contains("both gone"), "{reason}");
            }
            other => panic!("a vanished rename must ask, got {other:?}"),
        }

        // The target is someone else's file: foreign, leave untouched.
        // (The target carrying the source's identity is the engine-driven
        // lost-line test above.)
        let mut fake = rename_fixture();
        let planned = identity_of(&mut fake, "C:/a.txt");
        fake.write_file("C:/b.txt", b"someone else".to_vec());
        let steps = vec![rename_step("C:/a.txt", "C:/b.txt", Some(planned))];
        write_journal(&mut fake, OpKind::Rename, &steps, &[]);
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::Foreign);
    }

    #[test]
    fn cancelled_and_failed_steps_still_assess_the_disk() {
        // A cancel can precede the partial's deletion (the engine deletes
        // partials on cancel, but the crash can land first): the disk decides.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"alph".to_vec());
        let identity = identity_of(&mut fake, "D:/dst/a.txt");
        let mut second = copy_step();
        if let Step::CopyFile { destination, .. } = &mut second {
            *destination = PathBuf::from("D:/dst/z.txt");
        }
        let steps = vec![copy_step(), second];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[
                Record::DestIdentity { step: 0, identity },
                Record::Cancelled { step: 0 },
                Record::ItemFailed {
                    step: 1,
                    reason: "the disk refused the write".to_string(),
                },
            ],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].state, StepState::Cancelled);
        assert_eq!(report.steps[0].verdict, StepVerdict::OursIncomplete);
        assert_eq!(report.steps[0].dest_identity, Some(identity));
        assert_eq!(
            report.steps[1].state,
            StepState::Failed("the disk refused the write".to_string())
        );
        assert_eq!(report.steps[1].verdict, StepVerdict::NotStarted);
    }

    #[test]
    fn retargeted_records_move_the_classification_to_the_new_name() {
        // A keep-both decision: the planned name is taken by someone else's
        // file, the run retargeted to "a (2).txt" and wrote there.
        // Classification must follow the retargeted name — against the
        // planned name this step would read Foreign — while `plan` keeps the
        // planned paths for the resume executor.
        let mut fake = fixture();
        fake.write_file("D:/dst/a.txt", b"original".to_vec());
        fake.write_file("D:/dst/a (2).txt", b"alph".to_vec());
        let ours = identity_of(&mut fake, "D:/dst/a (2).txt");
        let steps = vec![copy_step()];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[
                Record::Retargeted {
                    step: 0,
                    from: "D:/dst/a.txt".to_string(),
                    to: "D:/dst/a (2).txt".to_string(),
                },
                Record::DestIdentity {
                    step: 0,
                    identity: ours,
                },
            ],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps[0].verdict, StepVerdict::OursIncomplete);
        assert_eq!(report.steps[0].dest_identity, Some(ours));
        match &report.plan[0] {
            Step::CopyFile { destination, .. } => {
                assert_eq!(destination, &PathBuf::from("D:/dst/a.txt"));
            }
            other => panic!("the plan keeps the planned copy, got {other:?}"),
        }
    }

    #[test]
    fn uncertain_files_are_collected_from_records_and_findings() {
        let mut fake = fixture();
        fake.write_file("C:/src/b.txt", b"beta".to_vec());
        // Step 0's destination: the plan's size, different bytes — a fresh
        // Uncertain finding. Step 1's destination was journalled uncertain
        // during the run (the file is absent now, so the record supplies it).
        fake.write_file("D:/dst/a.txt", b"omega".to_vec());
        let steps = vec![
            copy_step(),
            Step::CopyFile {
                source: PathBuf::from("C:/src/b.txt"),
                source_identity: None,
                destination: PathBuf::from("D:/dst/b.txt"),
                parent_identity: None,
                size: 4,
                verify: false,
            },
        ];
        write_journal(
            &mut fake,
            OpKind::Copy,
            &steps,
            &[
                Record::UncertainFile {
                    step: 1,
                    path: "D:/dst/b.txt".to_string(),
                },
                // A duplicate record for the fresh finding must not double it.
                Record::UncertainFile {
                    step: 0,
                    path: "D:/dst/a.txt".to_string(),
                },
            ],
        );
        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.uncertain.len(), 2);
        assert!(
            report
                .uncertain
                .iter()
                .any(|(path, _)| path == &PathBuf::from("D:/dst/a.txt"))
        );
        assert!(
            report
                .uncertain
                .iter()
                .any(|(path, _)| path == &PathBuf::from("D:/dst/b.txt"))
        );
    }

    #[test]
    fn reconcile_never_touches_the_world() {
        let mut fake = rich_fixture();
        let before_tree = fake.tree();
        let before_files: Vec<(String, Option<Vec<u8>>)> = before_tree
            .iter()
            .filter(|info| !info.is_dir)
            .map(|info| (info.path.clone(), fake.contents(Path::new(&info.path))))
            .collect();
        let before_lines = fake.journal_durable_line_count(&journal_path());

        let report = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(report.steps.len(), report.plan.len());

        assert_eq!(fake.tree(), before_tree);
        let after_files: Vec<(String, Option<Vec<u8>>)> = fake
            .tree()
            .iter()
            .filter(|info| !info.is_dir)
            .map(|info| (info.path.clone(), fake.contents(Path::new(&info.path))))
            .collect();
        assert_eq!(after_files, before_files);
        assert_eq!(
            fake.journal_durable_line_count(&journal_path()),
            before_lines
        );
    }

    #[test]
    fn reconciling_twice_yields_the_same_report() {
        let mut fake = rich_fixture();
        let first = reconcile(&mut fake, &journal_path()).unwrap();
        let second = reconcile(&mut fake, &journal_path()).unwrap();
        assert_eq!(first, second);
    }
}
