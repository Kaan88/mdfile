//! Delete to the Recycle Bin: planning, running, recovery and undo (PLAN §3.8, §5.4).
//!
//! Windows does the recycling, in another process ([`Bin`]). The engine's part is to
//! refuse what the bin might not take, to write down what it is about to hand over, and
//! to find out where every item really is before it says so.
//!
//! - **Before.** Links, cloud files, items without an identity, and everything the bin has
//!   no room for are refused while planning. The room is looked up again before every
//!   batch. It is an estimate either way.
//! - **Journal.** A flushed [`Record::RecycleIntent`] goes ahead of each item, and a
//!   [`Record::Recycled`] with its [`BinTicket`] follows. If that line is lost, the ticket
//!   can be found again: the bin's record names the path, and the item has its identity.
//! - **No blind retry.** Whatever answer comes, an item counts as recycled only with a
//!   ticket and as kept only when it is seen at its place. One without an answer is looked
//!   for at both. In neither place, it is reported as unknown, and nothing more is sent to
//!   that volume. After a helper that stopped answering, nothing more is sent at all.
//! - **Never permanent.** A failed recycle stays a failure. This module has no call that
//!   deletes an item for good.
//! - **Undo** restores each ticket's own item, the last one first, and never over
//!   anything. A name that is taken keeps the item in the bin and says so; the conflict
//!   sheet can then restore it elsewhere through [`Bin::restore`].
//!
//! Known gaps: whether an item came back with its access rights and a folder with its
//! last-access date is not compared. The engine does not read either.

use super::bin::{Bin, BinFault, BinState, BinTicket, MAX_BATCH, RecycleItem, Recycled};
use super::fs::{Attrs, FileIdentity, Flow, Fs, VolumeId};
use super::journal::{JournalEntry, JournalWriter, Record, hand_over};
use super::plan::{
    Loss, NotRecyclable, Plan, PlanError, Planner, Refusal, RefusedItem, Step, parent_of,
};
use super::recover::{Reconciliation, StepVerdict};
use super::run::{
    JobControl, Outcome, RunError, Skipped, fail_item, fail_journal, finish_run, journal_error,
    left_out_records,
};
use super::undo::{ItemOutcome, UndoError, UndoOutcome, format_io};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

const NO_BIN: &str = "no Recycle Bin can be reached from here";
const NOWHERE: &str = "it is neither at its place nor in the Recycle Bin";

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
        let mut bins: BTreeMap<VolumeId, Result<(u64, u64), NotRecyclable>> = BTreeMap::new();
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
        bins: &mut BTreeMap<VolumeId, Result<(u64, u64), NotRecyclable>>,
    ) -> Result<Result<Step, Refusal>, PlanError> {
        let refuse = |why| Ok(Err(Refusal::NotRecyclable(why)));
        let info = self.fs.stat(item).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => PlanError::SourceMissing(item.to_path_buf()),
            _ => PlanError::Io(error.to_string()),
        })?;
        let (Some(parent), Some(name)) = (parent_of(item), item.file_name()) else {
            return refuse(NotRecyclable::Volume);
        };
        if info.attrs.contains(Attrs::PLACEHOLDER) {
            return refuse(NotRecyclable::Placeholder);
        }
        if info.reparse.is_some() {
            return refuse(NotRecyclable::Link);
        }
        // The shell gets the path without links or `subst` in it: whose bin the item goes
        // to, and where it comes back to, must not depend on what they lead to by then.
        let source = match self.fs.final_path(parent) {
            Ok(real) => real.join(name),
            Err(error) => return refuse(NotRecyclable::Unclear(error.to_string())),
        };
        if source.to_str().is_none() {
            return Err(PlanError::NameNotRepresentable(source));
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
        let room = match bins.get(&identity.volume) {
            Some(room) => room.clone(),
            None => {
                let room = open_room(self.fs, &source, identity.volume);
                bins.insert(identity.volume, room.clone());
                room
            }
        };
        let (capacity, left) = match room {
            Ok(room) => room,
            Err(why) => return refuse(why),
        };
        let size = if info.is_dir() {
            match self.measure(&source) {
                Ok(size) => size,
                Err(why) => return refuse(why),
            }
        } else {
            info.size.saturating_add(info.alt_stream_bytes)
        };
        if size > capacity {
            return refuse(NotRecyclable::TooLarge { size, capacity });
        }
        if size > left {
            return refuse(NotRecyclable::NoRoom { size, room: left });
        }
        bins.insert(identity.volume, Ok((capacity, left - size)));
        Ok(Ok(Step::Recycle {
            source,
            source_identity: identity,
            size,
            modified: (!info.is_dir()).then_some(info.times.modified),
        }))
    }

    /// Every byte in a folder. Links in it are not followed: they go along as they are.
    fn measure(&mut self, folder: &Path) -> Result<u64, NotRecyclable> {
        let mut size = 0u64;
        let mut folders = vec![folder.to_path_buf()];
        while let Some(folder) = folders.pop() {
            let entries = self.fs.read_dir(&folder).map_err(|error| {
                NotRecyclable::Unclear(format!("{}: {error}", folder.display()))
            })?;
            for entry in entries {
                if entry.info.attrs.contains(Attrs::PLACEHOLDER) {
                    return Err(NotRecyclable::Placeholder);
                }
                if entry.info.reparse.is_some() {
                    continue;
                }
                size = size.saturating_add(entry.info.size);
                if entry.info.is_dir() {
                    if entry.name_is_approximate {
                        return Err(NotRecyclable::Unclear(format!(
                            "{} has a folder in it whose name cannot be read",
                            folder.display()
                        )));
                    }
                    folders.push(folder.join(&entry.name));
                }
            }
        }
        Ok(size)
    }
}

/// The capacity of the bin on `path`'s volume and what is left of it.
fn open_room(fs: &mut dyn Fs, path: &Path, volume: VolumeId) -> Result<(u64, u64), NotRecyclable> {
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
        BinState::Open { capacity, held } => Ok((capacity, capacity.saturating_sub(held))),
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
        return match fs.stat(source) {
            Ok(info) if info.identity == Some(identity) => (StepVerdict::NotStarted, None),
            _ => (
                StepVerdict::SourceChanged {
                    reason: "it was not deleted, and is no longer at its place".to_string(),
                },
                None,
            ),
        };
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

pub(super) fn execute(
    fs: &mut dyn Fs,
    plan: &Plan,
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
    let journal = JournalWriter::create(fs, journal_path, plan.kind, &preface, &plan.steps)
        .map_err(journal_error)?;
    Run {
        fs,
        journal,
        outcome,
        steps: &plan.steps,
        queue: (0..plan.steps.len()).collect(),
        blocked: BTreeSet::new(),
        now,
    }
    .run(control)
}

/// Go on with a job that was cut: what is in the bin stays there, with its ticket, and
/// what is still at its place is sent again.
pub(super) fn resume(
    fs: &mut dyn Fs,
    found: &Reconciliation,
    journal_path: &Path,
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
            (StepVerdict::Uncertain { reason }, None) => {
                outcome.uncertain.push(path.to_path_buf());
                Record::RecycleUnknown {
                    step: index,
                    reason: reason.clone(),
                }
            }
            (StepVerdict::SourceChanged { reason }, None) => {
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
    Run {
        fs,
        journal,
        outcome,
        steps: &found.working,
        queue,
        blocked: BTreeSet::new(),
        now,
    }
    .run(control)
}

struct Run<'a> {
    fs: &'a mut dyn Fs,
    journal: JournalWriter,
    outcome: Outcome,
    steps: &'a [Step],
    /// The steps still to do, in order.
    queue: VecDeque<usize>,
    /// Volumes where an item went missing: nothing more is sent there.
    blocked: BTreeSet<VolumeId>,
    now: Instant,
}

impl Run<'_> {
    fn run(mut self, control: &mut dyn JobControl) -> Result<Outcome, RunError> {
        while let Some(next) = self.queue.front().copied() {
            if self.journal.failed() {
                return Err(self.stopped());
            }
            if control.flow() == Flow::Cancel {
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
            let batch = self.next_batch();
            if batch.is_empty() {
                continue;
            }
            // From here on each of these may be anywhere, and the journal has to say so.
            let written = batch.iter().try_for_each(|(step, _)| {
                let intent = Record::RecycleIntent { step: *step };
                self.journal.append(self.fs, intent, self.now)
            });
            if let Err(error) = written.and_then(|()| self.journal.flush(self.fs)) {
                fail_journal(&mut self.outcome, &batch[0].1.path, error);
                return Err(self.stopped());
            }
            self.send(batch);
            // The tickets are what an undo starts from: they do not wait for the next batch.
            if self.journal.flush(self.fs).is_err() || self.journal.failed() {
                return Err(self.stopped());
            }
        }
        if self.journal.failed() {
            return Err(self.stopped());
        }
        finish_run(self.fs, &mut self.journal, self.outcome, &mut Vec::new())
    }

    fn stopped(&mut self) -> RunError {
        RunError::Stopped(Box::new(std::mem::take(&mut self.outcome)))
    }

    /// Take the next items off the queue that go to one bin together, after a last look
    /// at each and at the bin.
    fn next_batch(&mut self) -> Vec<(usize, RecycleItem)> {
        let mut batch: Vec<(usize, RecycleItem)> = Vec::new();
        let mut room = 0;
        while let Some(index) = self.queue.front().copied() {
            let Step::Recycle {
                source,
                source_identity,
                size,
                ..
            } = &self.steps[index]
            else {
                self.queue.pop_front();
                self.keep(index, "this is no step of a delete to the Recycle Bin");
                continue;
            };
            let volume = source_identity.volume;
            if batch.len() == MAX_BATCH
                || batch
                    .first()
                    .is_some_and(|(_, first)| first.identity.volume != volume)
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
            if batch.is_empty() {
                match open_room(self.fs, source, volume) {
                    Ok((_, left)) => room = left,
                    Err(why) => {
                        self.keep(index, &Refusal::NotRecyclable(why).reason());
                        continue;
                    }
                }
            }
            if *size > room {
                let why = NotRecyclable::NoRoom { size: *size, room };
                self.keep(index, &Refusal::NotRecyclable(why).reason());
                continue;
            }
            match self.fs.stat(source) {
                Ok(info) if info.identity == Some(*source_identity) => {}
                Ok(_) => {
                    self.keep(index, "something else has its name now");
                    continue;
                }
                Err(error) => {
                    self.keep(index, &format!("it is no longer there: {error}"));
                    continue;
                }
            }
            room -= size;
            batch.push((
                index,
                RecycleItem {
                    path: source.clone(),
                    identity: *source_identity,
                },
            ));
        }
        batch
    }

    fn send(&mut self, batch: Vec<(usize, RecycleItem)>) {
        let items: Vec<RecycleItem> = batch.iter().map(|(_, item)| item.clone()).collect();
        let answer = match self.fs.bin() {
            Some(bin) => bin.recycle(&items),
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
                for (index, _) in batch {
                    self.keep(index, &reason);
                }
                self.give_up(&reason);
                return;
            }
            Err(BinFault::Unknown { reason, ended }) => {
                for (index, item) in batch {
                    if ended {
                        self.settle(index, &item, &reason);
                    } else {
                        // Whoever has it may still move it: what a look shows is not final.
                        self.unknown(index, &item.path, &reason);
                    }
                }
                self.give_up(&format!("not sent to the Recycle Bin: {reason}"));
                return;
            }
        };
        // An item the batch did not get to goes again, unless it got to none at all.
        let mut waiting = Vec::new();
        let sent = items.len();
        for ((index, item), result) in batch.into_iter().zip(results) {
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
                Recycled::NotReached => match look_for(self.fs, &item) {
                    Whereabouts::AtPlace => waiting.push(index),
                    found => self.found(index, &item, "Windows did not get to it", found),
                },
            }
        }
        if waiting.len() == sent {
            for index in waiting {
                self.keep(index, "Windows did not get to it");
            }
        } else {
            for index in waiting.into_iter().rev() {
                self.queue.push_front(index);
            }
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
                self.blocked.insert(item.identity.volume);
                self.unknown(index, &item.path, &format!("{NOWHERE} ({reason})"));
            }
            Whereabouts::Unclear(what) => {
                self.unknown(index, &item.path, &format!("{reason}; {what}"));
            }
        }
    }

    fn recycled(&mut self, index: usize, ticket: BinTicket) {
        self.outcome.recycled += 1;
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

    fn unknown(&mut self, index: usize, path: &Path, reason: &str) {
        self.outcome.uncertain.push(path.to_path_buf());
        fail_item(&mut self.outcome, path, reason);
        let record = Record::RecycleUnknown {
            step: index,
            reason: reason.to_string(),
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
    let mut open: BTreeSet<usize> = BTreeSet::new();
    for entry in entries {
        match &entry.record {
            Record::Plan { steps: planned } => steps = planned,
            Record::RecycleIntent { step } | Record::RecycleUnknown { step, .. } => {
                open.insert(*step);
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
    for index in open {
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
            Whereabouts::AtPlace => continue,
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
        let modified = match steps.get(*index) {
            Some(Step::Recycle { modified, .. }) => *modified,
            _ => None,
        };
        match put_back(fs, &mut writer, *index, ticket, now) {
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

/// Restore one ticket. `Some` is why the item stays in the bin; an error is the undo
/// journal's.
fn put_back(
    fs: &mut dyn Fs,
    writer: &mut JournalWriter,
    index: usize,
    ticket: &BinTicket,
    now: Instant,
) -> io::Result<Option<String>> {
    const TAKEN: &str =
        "something else has its name now, and it stays in the Recycle Bin beside that";
    let to = ticket.original.as_path();
    let back = |info: &super::fs::FileInfo| info.identity == Some(ticket.identity);
    let there = match fs.stat(to) {
        Ok(info) if back(&info) => true,
        Ok(_) => return Ok(Some(TAKEN.to_string())),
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

fn folded(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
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
