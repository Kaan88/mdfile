//! Delete to the Recycle Bin: planning, running, recovery and undo (PLAN §3.8, §5.4).
//!
//! Windows does the recycling, in another process ([`Bin`]). The engine's part is to
//! refuse what the bin might not take, to write down what it is about to hand over, and
//! to find out where every item really is before it says so.
//!
//! - **Before.** Links, cloud files, items without an identity, and everything the bin has
//!   no room for are refused while planning. Before every batch the room and each item's
//!   size are looked up again, also in a resume, and whoever talks to Windows does it a
//!   last time right before each item ([`Room`]). They are estimates either way.
//! - **Journal.** A flushed [`Record::RecycleIntent`] goes ahead of each item, and a
//!   [`Record::Recycled`] with its [`BinTicket`] follows. If that line is lost, the ticket
//!   can be found again: the bin's record names the path, and the item has its identity.
//! - **No blind retry.** Whatever answer comes, an item counts as recycled only with a
//!   ticket and as kept only when it is seen at its place. One without an answer is looked
//!   for at both. In neither place, it is reported as unknown, and nothing more is sent to
//!   that volume, by a resume neither unless the owner says so
//!   ([`Decisions::trust_bin_again`]). After a helper that stopped answering, nothing more
//!   is sent at all.
//! - **One goes ahead.** The first item for a volume goes alone, until one has reached the
//!   bin there: a bin that deletes for good against everything Windows says costs one item.
//!   What a job saw go missing holds for the jobs after it too, if the caller passes it on
//!   ([`Outcome::untrusted_bins`]).
//! - **The right drive.** An item is gone only if its own volume says so. A drive that is
//!   not there, or another one under its letter, is said to be that.
//! - **Never permanent.** A failed recycle stays a failure. This module has no call that
//!   deletes an item for good.
//! - **Undo** restores each ticket's own item, the last one first, and never over
//!   anything. A name that is taken keeps the item in the bin and says so; the conflict
//!   sheet can then restore it elsewhere through [`Bin::restore`].
//!
//! Known gaps: whether an item came back with its access rights and a folder with its
//! last-access date is not compared. The engine does not read either.

use super::bin::{Bin, BinFault, BinState, BinTicket, MAX_BATCH, RecycleItem, Recycled};
use super::fs::{Attrs, FileIdentity, FileInfo, Flow, Fs, Reparse, VolumeId};
use super::journal::{JournalEntry, JournalWriter, Record, hand_over};
use super::plan::{
    Decisions, Loss, NotRecyclable, Plan, PlanError, Planner, Refusal, RefusedItem, Step, parent_of,
};
use super::recover::{Reconciliation, StepVerdict};
use super::run::{
    JobControl, Outcome, RunAll, RunError, Skipped, fail_item, fail_journal, finish_run,
    journal_error, left_out_records,
};
use super::undo::{ItemOutcome, UndoError, UndoOutcome, format_io};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Never sent closer to the limit than this part of the bin's capacity, or than the bytes
/// after it. Windows deletes an item that is larger than its bin for good, and says so only
/// afterwards; a folder can still grow after the last look; and how Windows rounds is its own.
const MARGIN: (u64, u64) = (64, 64 << 20);

const NO_BIN: &str = "no Recycle Bin can be reached from here";
const NOWHERE: &str = "it is neither at its place nor in the Recycle Bin";
/// Nothing is held against the bin then: Windows was never let at the item.
const LEFT: &str = "it was renamed, moved or saved anew before its turn, and was not deleted";
const MAY_STILL_GO: &str = "it is at its place, but Windows' helper had it and would not end, \
                            so it may still go to the Recycle Bin";

// ---- planning ------------------------------------------------------------------

impl Planner<'_> {
    pub(super) fn plan_recycle(&mut self, items: &[PathBuf]) -> Result<Plan, PlanError> {
        if items.is_empty() {
            return Err(PlanError::EmptySources);
        }
        let mut plan = Plan {
            kind: super::OpKind::Recycle,
            steps: Vec::new(),
            conflicts: Vec::new(),
            refused: Vec::new(),
            losses: Vec::new(),
            total_bytes: 0,
            // Nothing is written anywhere: the bin's room is checked per volume.
            free_bytes: 0,
            destination_volume: VolumeId(0),
        };
        // What each volume's bin holds at most, and what this plan leaves of it.
        let mut bins: BTreeMap<VolumeId, Result<Room, NotRecyclable>> = BTreeMap::new();
        let covered = self.covering_sources(items);
        for (item, covered) in items.iter().zip(covered) {
            let refusal = match covered {
                Some(parent) => Refusal::CoveredBySelectedParent { parent },
                None => match self.plan_recycle_item(item, &mut bins)? {
                    Ok(step) => {
                        if let Step::Recycle {
                            source_identity,
                            size,
                            ..
                        } = &step
                        {
                            plan.total_bytes += size;
                            if plan.steps.is_empty() {
                                plan.destination_volume = source_identity.volume;
                            }
                        }
                        plan.steps.push(step);
                        continue;
                    }
                    Err(refusal) => refusal,
                },
            };
            plan.refused.push(RefusedItem {
                path: item.clone(),
                refusal,
            });
        }
        Ok(plan)
    }

    fn plan_recycle_item(
        &mut self,
        item: &Path,
        bins: &mut BTreeMap<VolumeId, Result<Room, NotRecyclable>>,
    ) -> Result<Result<Step, Refusal>, PlanError> {
        let refuse = |why| Ok(Err(Refusal::NotRecyclable(why)));
        // One item that is gone or cannot be read does not hold up the others.
        let info = match self.fs.stat(item) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return refuse(NotRecyclable::Gone);
            }
            Err(error) => return refuse(NotRecyclable::Unclear(error.to_string())),
        };
        let (Some(parent), Some(name)) = (parent_of(item), item.file_name()) else {
            return refuse(NotRecyclable::Volume);
        };
        if let Some(why) = unfit(&info) {
            return refuse(why);
        }
        // The shell gets the path without links or `subst` in it: whose bin the item goes
        // to, and where it comes back to, must not depend on what they lead to by then.
        let source = match self.fs.final_path(parent) {
            Ok(real) => real.join(name),
            Err(error) => return refuse(NotRecyclable::Unclear(error.to_string())),
        };
        if source.to_str().is_none() {
            return Ok(Err(Refusal::NameNotUnicode));
        }
        if source
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
        {
            return refuse(NotRecyclable::InTheBin);
        }
        let Some(identity) = info.identity else {
            return Ok(Err(Refusal::IdentityUnknownDestructive));
        };
        let volume = identity.volume;
        let room = bins
            .entry(volume)
            .or_insert_with(|| Room::of(self.fs, &source, volume));
        let taken = match room {
            Ok(room) => room.take(self.fs, &source, &info, Measure::Listed, &mut || {}),
            Err(why) => Err(why.clone()),
        };
        let size = match taken {
            Ok(size) => size,
            Err(why) => return refuse(why),
        };
        Ok(Ok(Step::Recycle {
            source,
            source_identity: identity,
            size,
            modified: (!info.is_dir()).then_some(info.times.modified),
        }))
    }
}

/// Why an item of this kind is not sent, whatever its size.
pub fn unfit(info: &FileInfo) -> Option<NotRecyclable> {
    if info.attrs.contains(Attrs::PLACEHOLDER) {
        return Some(NotRecyclable::Placeholder);
    }
    match info.reparse {
        None => None,
        // A cloud service marks what it looks after. A file so marked that is not a
        // placeholder is on this PC, and is no link.
        Some(Reparse::Placeholder) => info.is_dir().then_some(NotRecyclable::CloudFolder),
        Some(Reparse::Symlink | Reparse::Junction | Reparse::Other) => Some(NotRecyclable::Link),
    }
}

/// How closely a folder is measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// By its listings, which cannot say what is in named streams. For the plan and before a
    /// batch: enough to say no early.
    Listed,
    /// Each file is opened for its streams too. For the moment before Windows gets the item.
    WithStreams,
}

/// Every byte in an item, as it is now. How Windows counts a folder is not known, so a file
/// in one counts with its content or with the space it takes on the disk, whichever is more.
/// `moving` is called as this gets on.
fn size_of(
    fs: &mut dyn Fs,
    item: &Path,
    info: &FileInfo,
    measure: Measure,
    moving: &mut dyn FnMut(),
) -> Result<u64, NotRecyclable> {
    if !info.is_dir() {
        return Ok(info.size.saturating_add(info.alt_stream_bytes));
    }
    // Links in a folder are not followed: they go along as they are.
    let mut size = info.alt_stream_bytes;
    let mut folders = vec![item.to_path_buf()];
    while let Some(folder) = folders.pop() {
        moving();
        let unclear = |what: &str| NotRecyclable::Unclear(format!("{} {what}", folder.display()));
        let entries = fs
            .read_dir(&folder)
            .map_err(|error| unclear(&format!("cannot be read: {error}")))?;
        for entry in entries {
            match unfit(&entry.info) {
                None => {}
                Some(NotRecyclable::Link) => match entry.info.reparse {
                    Some(Reparse::Symlink | Reparse::Junction) => continue,
                    _ if entry.info.is_dir() => {
                        return Err(unclear("has a folder of an unknown kind in it"));
                    }
                    _ => {}
                },
                Some(why) => return Err(why),
            }
            size = size.saturating_add(entry.info.size.max(entry.on_disk));
            // A name that cannot be read opens nothing, so its streams go uncounted.
            if measure == Measure::WithStreams && !entry.name_is_approximate {
                moving();
                match fs.stat(&folder.join(&entry.name)) {
                    Ok(exact) => size = size.saturating_add(exact.alt_stream_bytes),
                    // It left meanwhile.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(unclear(&format!(
                            "has {} in it, which cannot be read: {error}",
                            entry.name
                        )));
                    }
                }
            }
            if entry.info.is_dir() {
                if entry.name_is_approximate {
                    return Err(unclear("has a folder in it whose name cannot be read"));
                }
                folders.push(folder.join(&entry.name));
            }
        }
    }
    Ok(size)
}

/// The room in one volume's bin, less what has been taken off it since it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    capacity: u64,
    left: u64,
}

impl Room {
    /// The bin that `path` goes to, which has to be the one on `volume`.
    pub fn of(fs: &mut dyn Fs, path: &Path, volume: VolumeId) -> Result<Room, NotRecyclable> {
        let Some(bin) = fs.bin() else {
            return Err(NotRecyclable::Unclear(NO_BIN.to_string()));
        };
        let room = bin
            .bin_room(path)
            .map_err(|error| NotRecyclable::Unclear(error.to_string()))?;
        match room.state {
            BinState::Missing => Err(NotRecyclable::NoBin),
            BinState::Off => Err(NotRecyclable::BinOff),
            BinState::Open { .. } if room.volume != volume => Err(NotRecyclable::Unclear(
                "another drive answered for this one".to_string(),
            )),
            BinState::Open { capacity, held } => {
                let margin = (capacity / MARGIN.0).min(MARGIN.1);
                Ok(Room {
                    capacity,
                    left: capacity.saturating_sub(held).saturating_sub(margin),
                })
            }
        }
    }

    /// Measure the item that `info` describes, and take it off the room if it may go. This
    /// is every check of kind and size there is, for the plan, for each batch, and for the
    /// moment before Windows gets the item. `moving` is called as the measuring gets on.
    pub fn take(
        &mut self,
        fs: &mut dyn Fs,
        item: &Path,
        info: &FileInfo,
        measure: Measure,
        moving: &mut dyn FnMut(),
    ) -> Result<u64, NotRecyclable> {
        if let Some(why) = unfit(info) {
            return Err(why);
        }
        let size = size_of(fs, item, info, measure, moving)?;
        if size > self.capacity {
            return Err(NotRecyclable::TooLarge {
                size,
                capacity: self.capacity,
            });
        }
        if size > self.left {
            return Err(NotRecyclable::NoRoom {
                size,
                room: self.left,
            });
        }
        self.left -= size;
        Ok(size)
    }
}

// ---- where an item is ------------------------------------------------------------

/// What the disk says about one item.
enum Whereabouts {
    AtPlace,
    InBin(BinTicket),
    Nowhere,
    /// Nobody could look.
    Unclear(String),
}

/// Whether the volume that `path` is on now is the one it was on, or any, where that is not
/// known. `Err` says what else is the case; until it is back, nobody can tell what became of
/// an item there.
pub(super) fn on_its_drive(
    fs: &mut dyn Fs,
    path: &Path,
    volume: Option<VolumeId>,
) -> Result<(), String> {
    let mut at = path;
    while let Some(folder) = parent_of(at) {
        at = folder;
        match fs.volume(at) {
            Ok(there) if volume.is_none_or(|volume| there.id == volume) => return Ok(()),
            Ok(_) => return Err("another drive has its drive's letter now".to_string()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("its drive is not there".to_string())
}

fn look_for(fs: &mut dyn Fs, item: &RecycleItem) -> Whereabouts {
    match fs.stat(&item.path) {
        Ok(info) if info.identity == Some(item.identity) => return Whereabouts::AtPlace,
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Whereabouts::Unclear(error.to_string()),
    }
    let Some(bin) = fs.bin() else {
        return Whereabouts::Unclear(NO_BIN.to_string());
    };
    match bin.find_recycled(item) {
        Ok(Some(ticket)) => Whereabouts::InBin(ticket),
        Ok(None) => Whereabouts::Nowhere,
        Err(error) => Whereabouts::Unclear(error.to_string()),
    }
}

/// The ticket of an item that was sent and never heard of again, if the bin has it. An error
/// says why nobody could look.
pub(super) fn find(fs: &mut dyn Fs, item: &RecycleItem) -> Result<Option<BinTicket>, String> {
    match look_for(fs, item) {
        Whereabouts::InBin(ticket) => Ok(Some(ticket)),
        Whereabouts::AtPlace | Whereabouts::Nowhere => Ok(None),
        Whereabouts::Unclear(reason) => Err(reason),
    }
}

/// The verdict on one step, and the ticket if the item is in the bin.
pub(super) fn classify(
    fs: &mut dyn Fs,
    source: &Path,
    identity: FileIdentity,
    open: bool,
    ticket: &Option<BinTicket>,
) -> (StepVerdict, Option<BinTicket>) {
    if ticket.is_some() {
        return (StepVerdict::Completed, ticket.clone());
    }
    let item = RecycleItem {
        path: source.to_path_buf(),
        identity,
    };
    if !open {
        // It was never handed over, or came back: whatever became of it since is not ours.
        let why = match fs.stat(source) {
            Ok(info) if info.identity == Some(identity) => return (StepVerdict::NotStarted, None),
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.to_string()),
            _ => on_its_drive(fs, source, Some(identity.volume)),
        };
        let verdict = match why {
            Ok(()) => StepVerdict::SourceChanged {
                reason: "it was not deleted, and is no longer at its place".to_string(),
            },
            // It may still be there. A later look can tell.
            Err(reason) => StepVerdict::Uncertain { reason },
        };
        return (verdict, None);
    }
    match look_for(fs, &item) {
        Whereabouts::AtPlace => (StepVerdict::NotStarted, None),
        Whereabouts::InBin(ticket) => (StepVerdict::CompleteSurvivor, Some(ticket)),
        Whereabouts::Nowhere => (
            StepVerdict::Uncertain {
                reason: NOWHERE.to_string(),
            },
            None,
        ),
        Whereabouts::Unclear(reason) => (StepVerdict::Uncertain { reason }, None),
    }
}

// ---- running -------------------------------------------------------------------

/// The volumes that the caller has nothing sent to.
pub(super) fn blocked_bins(decisions: &Decisions) -> BTreeSet<VolumeId> {
    if decisions.trust_bin_again {
        BTreeSet::new()
    } else {
        decisions.untrusted_bins.clone()
    }
}

pub(super) fn execute(
    fs: &mut dyn Fs,
    plan: &Plan,
    blocked: BTreeSet<VolumeId>,
    journal_path: &Path,
    now: Instant,
    control: &mut dyn JobControl,
) -> Result<Outcome, RunError> {
    let outcome = Outcome {
        refused: plan
            .refused
            .iter()
            .filter(|item| !matches!(item.refusal, Refusal::CoveredBySelectedParent { .. }))
            .map(|item| Skipped {
                path: item.path.clone(),
                reason: item.refusal.reason(),
            })
            .collect(),
        ..Outcome::default()
    };
    let preface = left_out_records(&outcome);
    let mut journal = JournalWriter::create(fs, journal_path, plan.kind, &preface, &plan.steps)
        .map_err(journal_error)?;
    let queue = (0..plan.steps.len()).collect();
    Run::new(fs, &mut journal, outcome, &plan.steps, queue, blocked, now).run(control)
}

/// Send what a copy or a move has replaced, at its end: the steps in `queue`. The journal and
/// the job are the caller's, and so is the end of both. What stays is among the failures.
pub(super) fn send_backups(
    fs: &mut dyn Fs,
    journal: &mut JournalWriter,
    steps: &[Step],
    queue: VecDeque<usize>,
    blocked: BTreeSet<VolumeId>,
    now: Instant,
) -> Outcome {
    let mut run = Run::new(fs, journal, Outcome::default(), steps, queue, blocked, now);
    run.unchanged_only = true;
    match run.drain(&mut RunAll) {
        // The journal failed, and says so itself.
        Err(RunError::Stopped(outcome)) => *outcome,
        _ => run.outcome,
    }
}

/// Go on with a job that was cut: what is in the bin stays there, with its ticket, and
/// what is still at its place is sent again. Not to a volume where an item's whereabouts are
/// unknown: whatever took it there may take the next one. Only the owner can say otherwise.
pub(super) fn resume(
    fs: &mut dyn Fs,
    found: &Reconciliation,
    journal_path: &Path,
    decisions: &Decisions,
    now: Instant,
    control: &mut dyn JobControl,
) -> Result<Outcome, RunError> {
    let mut outcome = Outcome {
        refused: found.refused.clone(),
        ..Outcome::default()
    };
    let mut preface = vec![Record::Continues {
        journal: found.journal_path.to_string_lossy().to_string(),
    }];
    preface.extend(left_out_records(&outcome));
    fs.journal_claim(&found.journal_path)
        .map_err(journal_error)?;
    let mut journal = JournalWriter::create(fs, journal_path, found.kind, &preface, &found.working)
        .map_err(journal_error)?;
    // All that the cut run knew, and what was found since, before anything runs.
    let mut queue = VecDeque::new();
    let mut blocked = blocked_bins(decisions);
    for (index, step) in found.steps.iter().enumerate() {
        let path = found.working[index].primary_path();
        let record = match (&step.verdict, found.tickets.get(&index)) {
            (_, Some(ticket)) => {
                if step.verdict != StepVerdict::Completed {
                    outcome.recycled += 1;
                }
                Record::Recycled {
                    step: index,
                    ticket: ticket.clone(),
                }
            }
            (StepVerdict::NotStarted, None) => {
                queue.push_back(index);
                continue;
            }
            (StepVerdict::Uncertain { reason }, None)
                if let Some(ended) = found.handed_over.get(&index) =>
            {
                outcome.uncertain.push(path.to_path_buf());
                if let Step::Recycle {
                    source_identity, ..
                } = &found.working[index]
                {
                    outcome.untrusted_bins.insert(source_identity.volume);
                    if !decisions.trust_bin_again {
                        blocked.insert(source_identity.volume);
                    }
                }
                Record::RecycleUnknown {
                    step: index,
                    reason: reason.clone(),
                    ended: *ended,
                }
            }
            // It was never sent, so whatever keeps us from seeing it is not the bin's doing.
            (StepVerdict::Uncertain { reason } | StepVerdict::SourceChanged { reason }, None) => {
                fail_item(&mut outcome, path, reason);
                Record::ItemFailed {
                    step: index,
                    reason: reason.clone(),
                }
            }
            (verdict, None) => {
                return Err(RunError::Plan(format!(
                    "no delete to the Recycle Bin ends as {verdict:?}"
                )));
            }
        };
        journal.append(fs, record, now).map_err(journal_error)?;
    }
    journal.flush(fs).map_err(journal_error)?;
    hand_over(fs, &found.journal_path, journal_path, false).map_err(journal_error)?;
    let steps = &found.working;
    Run::new(fs, &mut journal, outcome, steps, queue, blocked, now).run(control)
}

/// An item on its way: its step, the item, and a file's date at the last look.
type Sent = (usize, RecycleItem, Option<i64>);

struct Run<'a> {
    fs: &'a mut dyn Fs,
    journal: &'a mut JournalWriter,
    outcome: Outcome,
    steps: &'a [Step],
    /// The steps still to do, in order.
    queue: VecDeque<usize>,
    /// Volumes where nobody knows what became of an item: nothing more is sent there.
    blocked: BTreeSet<VolumeId>,
    /// Volumes where this run has seen an item arrive in the bin.
    proven: BTreeSet<VolumeId>,
    /// The caller said stop while a batch was on its way.
    cancelled: bool,
    /// Only what is still as it was planned goes: nobody chose these items to be deleted.
    unchanged_only: bool,
    now: Instant,
}

impl<'a> Run<'a> {
    fn new(
        fs: &'a mut dyn Fs,
        journal: &'a mut JournalWriter,
        outcome: Outcome,
        steps: &'a [Step],
        queue: VecDeque<usize>,
        blocked: BTreeSet<VolumeId>,
        now: Instant,
    ) -> Self {
        Run {
            fs,
            journal,
            outcome,
            steps,
            queue,
            blocked,
            proven: BTreeSet::new(),
            cancelled: false,
            unchanged_only: false,
            now,
        }
    }

    fn run(mut self, control: &mut dyn JobControl) -> Result<Outcome, RunError> {
        if let Some(next) = self.drain(control)? {
            self.outcome.cancelled = true;
            let written = self
                .journal
                .write_now(self.fs, &Record::Cancelled { step: next })
                .and_then(|()| {
                    let done = Record::Done { completed: false };
                    self.journal.write_now(self.fs, &done)
                });
            return match written {
                Ok(()) => Ok(self.outcome),
                Err(_) => Err(self.stopped()),
            };
        }
        finish_run(self.fs, self.journal, self.outcome, &mut Vec::new())
    }

    /// Work through the queue. `Some` is the step the caller said stop before.
    fn drain(&mut self, control: &mut dyn JobControl) -> Result<Option<usize>, RunError> {
        while let Some(next) = self.queue.front().copied() {
            if self.journal.failed() {
                return Err(self.stopped());
            }
            if self.cancelled || control.flow() == Flow::Cancel {
                return Ok(Some(next));
            }
            let batch = self.next_batch();
            if batch.is_empty() {
                continue;
            }
            // From here on each of these may be anywhere, and the journal has to say so.
            let written = batch.iter().try_for_each(|(step, _, modified)| {
                let intent = Record::RecycleIntent {
                    step: *step,
                    modified: *modified,
                };
                self.journal.append(self.fs, intent, self.now)
            });
            if let Err(error) = written.and_then(|()| self.journal.flush(self.fs)) {
                fail_journal(&mut self.outcome, &batch[0].1.path, error);
                return Err(self.stopped());
            }
            self.send(batch, control);
            // The tickets are what an undo starts from: they do not wait for the next batch.
            if self.journal.flush(self.fs).is_err() || self.journal.failed() {
                return Err(self.stopped());
            }
        }
        if self.journal.failed() {
            return Err(self.stopped());
        }
        Ok(None)
    }

    fn stopped(&mut self) -> RunError {
        RunError::Stopped(Box::new(std::mem::take(&mut self.outcome)))
    }

    /// Take the next items off the queue that go to one bin together, after a last look
    /// at each and at the bin.
    fn next_batch(&mut self) -> Vec<Sent> {
        let mut batch: Vec<Sent> = Vec::new();
        // The volume the batch is for, and what is left in its bin.
        let mut bin: Option<(VolumeId, Room)> = None;
        while let Some(index) = self.queue.front().copied() {
            let Step::Recycle {
                source,
                source_identity,
                size,
                modified,
            } = &self.steps[index]
            else {
                self.queue.pop_front();
                self.keep(index, "this is no step of a delete to the Recycle Bin");
                continue;
            };
            let volume = source_identity.volume;
            let most = if self.proven.contains(&volume) {
                MAX_BATCH
            } else {
                1
            };
            if batch.len() == most
                || batch
                    .first()
                    .is_some_and(|(_, first, _)| first.identity.volume != volume)
            {
                break;
            }
            self.queue.pop_front();
            if self.blocked.contains(&volume) {
                self.keep(
                    index,
                    "not sent to the Recycle Bin: another item of this drive went missing",
                );
                continue;
            }
            let info = match self.fs.stat(source) {
                Ok(info) if info.identity == Some(*source_identity) => info,
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    self.keep(index, &format!("it cannot be read: {error}"));
                    continue;
                }
                other => {
                    let why = match on_its_drive(self.fs, source, Some(volume)) {
                        Err(why) => why,
                        Ok(()) if other.is_ok() => "something else has its name now".to_string(),
                        Ok(()) => "it is no longer there".to_string(),
                    };
                    self.keep(index, &why);
                    continue;
                }
            };
            if self.unchanged_only
                && (Some(info.times.modified) != *modified
                    || info.size.saturating_add(info.alt_stream_bytes) != *size)
            {
                self.keep(index, "it was changed after it was replaced");
                continue;
            }
            // Hours can lie between the plan and this, and days before a resume.
            let room = match bin {
                Some((of, room)) if of == volume => Ok(room),
                _ => Room::of(self.fs, source, volume),
            };
            let checked = room.and_then(|mut room| {
                let taken = room.take(self.fs, source, &info, Measure::Listed, &mut || {});
                bin = Some((volume, room));
                taken
            });
            if let Err(why) = checked {
                self.keep(index, &Refusal::NotRecyclable(why).reason());
                continue;
            }
            batch.push((
                index,
                RecycleItem {
                    path: source.clone(),
                    identity: *source_identity,
                },
                (!info.is_dir()).then_some(info.times.modified),
            ));
        }
        batch
    }

    fn send(&mut self, batch: Vec<Sent>, control: &mut dyn JobControl) {
        let items: Vec<RecycleItem> = batch.iter().map(|(_, item, _)| item.clone()).collect();
        let cancelled = &mut self.cancelled;
        let mut go_on = || {
            *cancelled |= control.flow() == Flow::Cancel;
            !*cancelled
        };
        let answer = match self.fs.bin() {
            Some(bin) => bin.recycle(&items, &mut go_on),
            None => Err(BinFault::NotSent(NO_BIN.to_string())),
        };
        let results = match answer {
            Ok(results) if results.len() == items.len() => results,
            Ok(_) => {
                let what = "the answer does not fit the question";
                vec![Recycled::Unknown(what.to_string()); items.len()]
            }
            Err(BinFault::NotSent(reason)) => {
                let reason = format!("not sent to the Recycle Bin: {reason}");
                for (index, ..) in batch {
                    self.keep(index, &reason);
                }
                self.give_up(&reason);
                return;
            }
            Err(BinFault::Unknown { reason, ended }) => {
                for (index, item, _) in batch {
                    self.unanswered(index, &item, &reason, ended);
                }
                self.give_up(&format!("not sent to the Recycle Bin: {reason}"));
                return;
            }
        };
        // An item the batch did not get to goes again, unless it got to none at all.
        let mut waiting = Vec::new();
        let mut silent = None;
        let sent = items.len();
        for ((index, item, _), result) in batch.into_iter().zip(results) {
            match result {
                Recycled::Done(ticket)
                    if ticket.identity == item.identity && ticket.original == item.path =>
                {
                    self.recycled(index, ticket);
                }
                Recycled::Done(_) => {
                    self.settle(index, &item, "Windows named another item than the one sent");
                }
                Recycled::Refused(reason) | Recycled::Unknown(reason) => {
                    self.settle(index, &item, &reason);
                }
                Recycled::NoAnswer { reason, ended } => {
                    self.unanswered(index, &item, &reason, ended);
                    silent = Some(reason);
                }
                Recycled::Stopped(reason) => match look_for(self.fs, &item) {
                    Whereabouts::Nowhere => self.keep(index, &format!("{LEFT} ({reason})")),
                    found => self.found(index, &item, &reason, found),
                },
                Recycled::NotReached => match look_for(self.fs, &item) {
                    Whereabouts::AtPlace => waiting.push(index),
                    Whereabouts::Nowhere => self.keep(index, LEFT),
                    found => self.found(index, &item, "Windows did not get to it", found),
                },
            }
        }
        if waiting.len() == sent && !self.cancelled {
            for index in waiting {
                self.keep(index, "Windows did not get to it");
            }
        } else {
            for index in waiting.into_iter().rev() {
                self.queue.push_front(index);
            }
        }
        if let Some(reason) = silent {
            self.give_up(&format!("not sent to the Recycle Bin: {reason}"));
        }
    }

    /// It was sent, and no answer came.
    fn unanswered(&mut self, index: usize, item: &RecycleItem, reason: &str, ended: bool) {
        if ended {
            self.settle(index, item, reason);
        } else {
            // Whoever has it may still move it: what a look shows is not final.
            self.unknown(index, item, reason, false);
        }
    }

    /// Find out where an item is that was not reported recycled, and say so.
    fn settle(&mut self, index: usize, item: &RecycleItem, reason: &str) {
        let found = look_for(self.fs, item);
        self.found(index, item, reason, found);
    }

    fn found(&mut self, index: usize, item: &RecycleItem, reason: &str, found: Whereabouts) {
        match found {
            Whereabouts::AtPlace => self.keep(index, reason),
            Whereabouts::InBin(ticket) => self.recycled(index, ticket),
            Whereabouts::Nowhere => {
                self.unknown(index, item, &format!("{NOWHERE} ({reason})"), true);
            }
            Whereabouts::Unclear(what) => {
                self.unknown(index, item, &format!("{reason}; {what}"), true);
            }
        }
    }

    fn recycled(&mut self, index: usize, ticket: BinTicket) {
        self.outcome.recycled += 1;
        self.proven.insert(ticket.identity.volume);
        let path = ticket.original.clone();
        let record = Record::Recycled {
            step: index,
            ticket,
        };
        if let Err(error) = self.journal.append(self.fs, record, self.now) {
            fail_journal(&mut self.outcome, &path, error);
        }
    }

    /// The item is at its place, or was never sent.
    fn keep(&mut self, index: usize, reason: &str) {
        let path = self.steps[index].primary_path().to_path_buf();
        fail_item(&mut self.outcome, &path, reason);
        let record = Record::ItemFailed {
            step: index,
            reason: reason.to_string(),
        };
        // A failure marks the writer, and the run stops on that.
        let _ = self.journal.append(self.fs, record, self.now);
    }

    /// Nobody knows where the item is, so nothing more goes where it went.
    fn unknown(&mut self, index: usize, item: &RecycleItem, reason: &str, ended: bool) {
        self.blocked.insert(item.identity.volume);
        self.outcome.untrusted_bins.insert(item.identity.volume);
        self.outcome.uncertain.push(item.path.clone());
        fail_item(&mut self.outcome, &item.path, reason);
        let record = Record::RecycleUnknown {
            step: index,
            reason: reason.to_string(),
            ended,
        };
        let _ = self.journal.append(self.fs, record, self.now);
    }

    /// Nothing more is sent.
    fn give_up(&mut self, reason: &str) {
        for index in std::mem::take(&mut self.queue) {
            self.keep(index, reason);
        }
    }
}

// ---- undo ------------------------------------------------------------------------

/// Put back what a delete to the bin took away; see [`super::undo::undo`], which has
/// claimed and read the journal already.
pub(super) fn undo(
    fs: &mut dyn Fs,
    original_journal: &Path,
    undo_journal: &Path,
    entries: &[JournalEntry],
    now: Instant,
) -> Result<UndoOutcome, UndoError> {
    let mut steps: &[Step] = &[];
    let mut tickets: BTreeMap<usize, BinTicket> = BTreeMap::new();
    // Handed over and never heard of. False: whoever had it may not have ended.
    let mut open: BTreeMap<usize, bool> = BTreeMap::new();
    // Each file's date when it went, or when it was planned if a journal carried it over.
    let mut dates: BTreeMap<usize, Option<i64>> = BTreeMap::new();
    for entry in entries {
        match &entry.record {
            Record::Plan { steps: planned } => {
                steps = planned;
                dates.extend(steps.iter().enumerate().map(|(index, step)| match step {
                    Step::Recycle { modified, .. } => (index, *modified),
                    _ => (index, None),
                }));
            }
            Record::RecycleIntent { step, modified } => {
                open.insert(*step, true);
                dates.insert(*step, *modified);
            }
            Record::RecycleUnknown { step, ended, .. } => {
                open.insert(*step, *ended);
            }
            Record::ItemFailed { step, .. } => {
                open.remove(step);
            }
            Record::Recycled { step, ticket } => {
                open.remove(step);
                tickets.insert(*step, ticket.clone());
            }
            _ => {}
        }
    }
    if steps.is_empty() {
        return Err(UndoError::NothingToUndo(original_journal.to_path_buf()));
    }
    let mut kept = Vec::new();
    for (index, ended) in open {
        let Some(Step::Recycle {
            source,
            source_identity,
            ..
        }) = steps.get(index)
        else {
            continue;
        };
        let item = RecycleItem {
            path: source.clone(),
            identity: *source_identity,
        };
        let reason = match look_for(fs, &item) {
            Whereabouts::AtPlace if ended => continue,
            Whereabouts::AtPlace => MAY_STILL_GO.to_string(),
            Whereabouts::InBin(ticket) => {
                tickets.insert(index, ticket);
                continue;
            }
            Whereabouts::Nowhere => NOWHERE.to_string(),
            Whereabouts::Unclear(reason) => reason,
        };
        kept.push(ItemOutcome::Kept {
            path: item.path,
            reason,
        });
    }

    let undoes = Record::Undoes {
        journal: original_journal.to_string_lossy().to_string(),
    };
    let kind = super::OpKind::Recycle;
    let mut writer = JournalWriter::create(fs, undo_journal, kind, &[undoes], &[])
        .map_err(|error| UndoError::Journal(format_io(undo_journal, &error)))?;
    hand_over(fs, original_journal, undo_journal, true)
        .map_err(|error| UndoError::Journal(format_io(original_journal, &error)))?;
    let mut outcome = UndoOutcome {
        restored: 0,
        kept,
        losses: Vec::new(),
        completed: false,
    };
    // The last one first: two items of one name went one after the other, and so on.
    for (index, ticket) in tickets.iter().rev() {
        let modified = dates.get(index).copied().flatten();
        match put_back(fs, &mut writer, *index, ticket, &ticket.original, now) {
            Ok(None) => {
                outcome.restored += 1;
                let changed = modified.is_some_and(|planned| {
                    fs.stat(&ticket.original)
                        .is_ok_and(|info| info.times.modified != planned)
                });
                if changed {
                    // Another hard link of the file, or somebody at work in the bin.
                    outcome.losses.push(Loss {
                        path: ticket.original.clone(),
                        reason: "it is back with changes made after it was deleted".to_string(),
                    });
                }
            }
            Ok(Some(reason)) => outcome.kept.push(ItemOutcome::Kept {
                path: ticket.original.clone(),
                reason,
            }),
            Err(error) => return Err(UndoError::Journal(format_io(undo_journal, &error))),
        }
    }
    outcome.completed = outcome.kept.is_empty() && outcome.losses.is_empty();
    let done = Record::Done {
        completed: outcome.completed,
    };
    writer
        .write_now(fs, &done)
        .map_err(|error| UndoError::Journal(format_io(undo_journal, &error)))?;
    Ok(outcome)
}

/// Restore one ticket's item to `to`, a real path on its volume. `Some` is why the item stays
/// in the bin; an error is the undo journal's.
pub(super) fn put_back(
    fs: &mut dyn Fs,
    writer: &mut JournalWriter,
    index: usize,
    ticket: &BinTicket,
    to: &Path,
    now: Instant,
) -> io::Result<Option<String>> {
    const TAKEN: &str =
        "something else has its name now, and it stays in the Recycle Bin beside that";
    let back = |info: &super::fs::FileInfo| info.identity == Some(ticket.identity);
    let there = match fs.stat(to) {
        Ok(info) if back(&info) => true,
        // On its own drive, that is: this fails on any other.
        Ok(_) => {
            return Ok(Some(match bin_of(fs).and_then(|bin| bin.in_bin(ticket)) {
                Ok(true) => TAKEN.to_string(),
                Ok(false) => "it is no longer in the Recycle Bin".to_string(),
                Err(error) => error.to_string(),
            }));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Ok(Some(error.to_string())),
    };
    let in_bin = match bin_of(fs).and_then(|bin| bin.in_bin(ticket)) {
        Ok(in_bin) => in_bin,
        Err(error) => return Ok(Some(error.to_string())),
    };
    match (there, in_bin) {
        // Back already: an earlier undo was cut, or the owner did it.
        (true, false) => {
            let _ = bin_of(fs).and_then(|bin| bin.clear_record(ticket));
            return Ok(None);
        }
        // Another hard link of the same file came to have the name.
        (true, true) => return Ok(Some(TAKEN.to_string())),
        (false, false) => {
            return Ok(Some("it is no longer in the Recycle Bin".to_string()));
        }
        (false, true) => {}
    }
    if let Some(folder) = parent_of(to)
        && let Err(problem) = folder_for(fs, writer, index, folder)
    {
        return match problem {
            FolderProblem::Journal(error) => Err(error),
            FolderProblem::Kept(reason) => Ok(Some(reason)),
        };
    }
    match bin_of(fs).and_then(|bin| bin.restore(ticket, to)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Ok(Some(TAKEN.to_string()));
        }
        Err(error) => {
            // The move may have been made all the same.
            if !fs.stat(to).is_ok_and(|info| back(&info)) {
                return Ok(Some(format!("it could not be put back: {error}")));
            }
        }
    }
    if !fs.stat(to).is_ok_and(|info| back(&info)) {
        return Ok(Some(
            "it left the Recycle Bin and is not at its place".to_string(),
        ));
    }
    let restored = Record::Restored {
        ticket: ticket.clone(),
    };
    writer.append(fs, restored, now)?;
    // The record is only what the bin's window lists. Left behind, it names an item that
    // is gone, as Windows' own restore leaves it.
    let _ = bin_of(fs).and_then(|bin| bin.clear_record(ticket));
    Ok(None)
}

fn bin_of(fs: &mut dyn Fs) -> io::Result<&mut dyn Bin> {
    fs.bin()
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, NO_BIN))
}

/// For comparing two real paths: a root has a separator at its end, or not.
fn folded(path: &Path) -> String {
    let path = path.to_string_lossy().to_lowercase().replace('\\', "/");
    path.trim_end_matches('/').to_string()
}

enum FolderProblem {
    Journal(io::Error),
    Kept(String),
}

/// Make sure `folder` is there and is still the place it was: it is made again if it is
/// gone (PLAN §3.8), and not used if a link now leads elsewhere.
fn folder_for(
    fs: &mut dyn Fs,
    writer: &mut JournalWriter,
    index: usize,
    folder: &Path,
) -> Result<(), FolderProblem> {
    let mut missing = Vec::new();
    let mut at = folder;
    loop {
        match fs.stat(at) {
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing.push(at),
            Err(error) => return Err(FolderProblem::Kept(error.to_string())),
        }
        let Some(parent) = parent_of(at) else {
            return Err(FolderProblem::Kept("its drive is not there".to_string()));
        };
        at = parent;
    }
    match fs.final_path(at) {
        // A folder may have changed the case of its name since. A link changes more.
        Ok(real) if folded(&real) == folded(at) => {}
        Ok(_) => {
            return Err(FolderProblem::Kept(format!(
                "{} leads somewhere else now",
                at.display()
            )));
        }
        Err(error) => return Err(FolderProblem::Kept(error.to_string())),
    }
    for folder in missing.into_iter().rev() {
        let identity = match fs.create_dir(folder) {
            Ok(identity) => identity,
            Err(error) => {
                return Err(FolderProblem::Kept(format!(
                    "its folder could not be made again: {error}"
                )));
            }
        };
        let made = Record::FolderCreated {
            step: index,
            path: folder.to_string_lossy().to_string(),
            identity,
        };
        writer
            .write_now(fs, &made)
            .map_err(FolderProblem::Journal)?;
    }
    Ok(())
}
