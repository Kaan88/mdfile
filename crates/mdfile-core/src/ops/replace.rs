//! Replace: a new file takes an old one's place, and the old one can be had back
//! (PLAN §3.8, §5.4).
//!
//! No call here ever writes over a file. The new one gets a name of its own first, then the
//! old one leaves its name, then the new one takes it, by renames that fail when the name is
//! taken. At every moment the old file is at its place, in its backup beside it, or in the
//! Recycle Bin with a ticket.
//!
//! - **Before.** The owner is asked about two files. A folder, a link or a cloud file that is
//!   not on this PC is not replaced, nor is a file by itself under another of its names.
//! - **Steps.** A copy becomes a copy to a short temporary name in the destination's folder,
//!   which everything that holds for a copy holds for, and a [`Step::Replace`]; a move on one
//!   volume is the latter alone. The names are picked, and seen to be free, before the plan
//!   is written, so a cut never leaves a file that the journal cannot name.
//! - **Run** ([`run`]). The new file is on the device and holds what its source does. The old
//!   one must still be what the owner was shown: same file, size and date. What has the name
//!   by then in its place, or takes it in between, is left alone and the item fails. A
//!   [`Record::Moving`] is on the device before each rename, a [`Record::Renamed`] follows.
//!   A step that fails brings the old file back and removes the temporary one.
//! - **The backup** goes to the bin at the job's end, as a step of its own, through
//!   [`super::recycle`]. Where there is no bin, or it does not take the file, the backup stays
//!   and the outcome lists it ([`Outcome::backups`]). Nothing here deletes it.
//! - **After a cut** the disk says how far a replacement got, with the journal for what it
//!   cannot tell, and the same code goes on from there.
//! - **Undo** first takes the new file away, by the rules for a copy or a move, and only then
//!   brings the old one back, to its own name if that is free. Where the new file has to stay,
//!   the old one stays too, and the reason says where it is.
//!
//! Known gaps: the new file has the access rights of the folder, not those of the file it
//! replaces. Between the two renames the name is free for a moment. The renames are asked to
//! reach the device ([`Fs::rename_durably`]) and a resume looks at the disk again, but nobody
//! has cut the power to try it.

use super::bin::{BinTicket, RecycleItem};
use super::fs::{FileIdentity, FileInfo, Fs, Patience, VolumeId, same_time};
use super::journal::{JournalWriter, Record};
use super::plan::{
    Conflict, ConflictChoice, Decisions, MAX_NAME_CHARS, MAX_SUFFIX_ATTEMPTS, NotRecyclable,
    Replaced, Step, parent_of,
};
use super::recover::{Reconciliation, StepReconciliation, StepVerdict};
use super::run::{
    Backup, Outcome, Skipped, VerifiedCopy, fail_item, fail_journal, keep_both_destination,
    stands_apart,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

const CHANGED: &str = "the file with its name is not the one you chose to replace any more, \
                       so nothing was replaced";
const TAKEN: &str = "another file took its name during the operation, so nothing was replaced";

// ---- before the run --------------------------------------------------------------

/// Whether the file `info` describes is the one the owner was shown, unchanged.
fn unchanged(info: &FileInfo, old: &Replaced) -> bool {
    is_it(info, old)
        && info.size == old.size
        && (info.times.modified == old.modified
            || old.identity.is_none() && same_time(info.times.modified, old.modified))
}

/// Whether it is that file, whatever has become of its content. A volume without identities
/// has only size and date to go by.
fn is_it(info: &FileInfo, old: &Replaced) -> bool {
    !info.is_dir()
        && info.identity == old.identity
        && (old.identity.is_some()
            || info.size == old.size && same_time(info.times.modified, old.modified))
}

/// Why something of this kind is not replaced.
fn unfit(info: &FileInfo) -> Option<&'static str> {
    if info.is_dir() {
        return Some("a folder has its name, and a file does not replace a folder");
    }
    match super::recycle::unfit(info)? {
        NotRecyclable::Placeholder => {
            Some("the file with its name is a cloud file that is not on this PC")
        }
        _ => Some("a link has its name, and links are not replaced"),
    }
}

/// Turns the steps that are to replace something into what that takes.
struct Planning<'a> {
    fs: &'a mut dyn Fs,
    /// Goes into the names, so that two jobs do not pick the same ones.
    seed: String,
    /// The names the plan uses, as most volumes compare them.
    used: BTreeSet<String>,
    /// The files it copies or moves. One that is on its way does not give way to another.
    sources: BTreeSet<String>,
    /// What this job replaces already. Two files cannot both take one file's place.
    replaced: BTreeSet<String>,
    /// For the plan's end: one for every backup that may go to a bin.
    to_the_bin: Vec<Step>,
}

/// A name as most volumes compare it.
fn folded(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

impl<'a> Planning<'a> {
    fn new<'s>(
        fs: &'a mut dyn Fs,
        journal_path: &Path,
        steps: impl Iterator<Item = &'s Step> + Clone,
    ) -> Self {
        let source_of = |step: &Step| match step {
            Step::CopyFile { source, .. } | Step::Rename { from: source, .. } => {
                Some(folded(source))
            }
            _ => None,
        };
        Planning {
            fs,
            seed: journal_path.to_string_lossy().to_string(),
            sources: steps.clone().filter_map(source_of).collect(),
            used: steps.map(|step| folded(step.primary_path())).collect(),
            replaced: BTreeSet::new(),
            to_the_bin: Vec::new(),
        }
    }

    /// The steps that take the place of `step`, a copy or a rename of a file, when what has
    /// its name gives way. An error is why it cannot.
    fn replace(
        &mut self,
        step: &Step,
        shown: &dyn Fn(&FileInfo) -> bool,
    ) -> Result<Vec<Step>, String> {
        let (source, source_identity, destination, parent_identity) = match step {
            Step::CopyFile {
                source,
                source_identity,
                destination,
                parent_identity,
                ..
            } => (source, *source_identity, destination, *parent_identity),
            Step::Rename {
                from,
                source_identity,
                to,
                parent_identity,
            } => (from, *source_identity, to, *parent_identity),
            _ => return Err("only a file replaces a file".to_string()),
        };
        let (Some(folder), Some(name)) = (parent_of(destination), destination.file_name()) else {
            return Err("it has no folder".to_string());
        };
        let info = self
            .fs
            .stat(destination)
            .map_err(|error| format!("the file with its name cannot be looked at: {error}"))?;
        if let Some(why) = unfit(&info) {
            return Err(why.to_string());
        }
        if !shown(&info) {
            return Err(CHANGED.to_string());
        }
        if self.sources.contains(&folded(destination)) {
            return Err("the file with its name is one of those chosen".to_string());
        }
        if self.replaced.contains(&folded(destination)) {
            return Err(
                "another of the chosen files replaces the one with this name already".to_string(),
            );
        }
        // The old file's own capitals. A volume that cannot name a path back has none to give,
        // and a file with two names may answer with the other one.
        let real = self.fs.final_path(destination).ok();
        let own_name = real
            .as_deref()
            .and_then(Path::file_name)
            .filter(|real| folded(Path::new(real)) == folded(Path::new(name)))
            .unwrap_or(name);
        let old = Replaced {
            path: folder.join(own_name),
            identity: info.identity,
            size: info.size,
            modified: info.times.modified,
        };
        let temporary = match step {
            Step::CopyFile { .. } => Some(self.free_name(folder, destination, &|hash| {
                format!("~mdfile-{hash:08x}.tmp")
            })?),
            _ => None,
        };
        let own_name = own_name.to_string_lossy().to_string();
        let backup = self.free_name(folder, destination, &|hash| backup_name(&own_name, hash))?;
        // Without an identity the bin takes nothing, and the backup stays.
        if let (Some(identity), Ok(folder)) = (old.identity, self.fs.final_path(folder))
            && let Some(name) = backup.file_name()
        {
            self.to_the_bin.push(Step::Recycle {
                source: folder.join(name),
                source_identity: identity,
                size: info.size.saturating_add(info.alt_stream_bytes),
                modified: Some(old.modified),
            });
        }
        self.replaced.insert(folded(destination));
        let swap = Step::Replace {
            source: source.clone(),
            source_identity,
            destination: destination.clone(),
            parent_identity,
            temporary: temporary.clone(),
            old,
            backup,
        };
        Ok(match (step, temporary) {
            (Step::CopyFile { .. }, Some(temporary)) => {
                let mut copy = step.clone();
                if let Step::CopyFile { destination, .. } = &mut copy {
                    *destination = temporary;
                }
                vec![copy, swap]
            }
            _ => vec![swap],
        })
    }

    /// A name in `folder` that nothing has and this plan does not use.
    fn free_name(
        &mut self,
        folder: &Path,
        destination: &Path,
        name: &dyn Fn(u32) -> String,
    ) -> Result<PathBuf, String> {
        for attempt in 0..MAX_SUFFIX_ATTEMPTS {
            // FNV-1a: it only has to spread, the disk is asked in any case.
            let mut hash: u32 = 0x811c_9dc5;
            let words = [&self.seed, &folded(destination), &attempt.to_string()];
            for byte in words.iter().flat_map(|word| word.bytes().chain([0])) {
                hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
            }
            let path = folder.join(name(hash));
            if !self.used.contains(&folded(&path))
                && matches!(self.fs.stat(&path), Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                self.used.insert(folded(&path));
                return Ok(path);
            }
        }
        Err("no free name was found beside the file with its name".to_string())
    }
}

/// `report (replaced 1a2b3c).docx`: in the bin's window, and where there is no bin, the owner
/// has to see what it is. The stem gives way where the name would get too long.
fn backup_name(name: &str, hash: u32) -> String {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && extension.chars().count() <= 20 => {
            (stem, format!(".{extension}"))
        }
        _ => (name, String::new()),
    };
    let tail = format!(" (replaced {:06x}){extension}", hash & 0x00ff_ffff);
    let mut room = MAX_NAME_CHARS.saturating_sub(tail.encode_utf16().count());
    let stem: String = stem
        .chars()
        .take_while(|letter| {
            let fits = letter.len_utf16() <= room;
            room = room.saturating_sub(letter.len_utf16());
            fits
        })
        .collect();
    format!("{}{tail}", stem.trim_end())
}

/// Rewrite `steps` so that the new files of `chosen` replace what has their names. What cannot
/// be is taken out, and comes back with the reason.
pub(super) fn choose(
    fs: &mut dyn Fs,
    journal_path: &Path,
    chosen: &[&Conflict],
    steps: Vec<Step>,
) -> (Vec<Step>, Vec<Skipped>) {
    let mut refused = Vec::new();
    // Two folders have merged by now, unless a link is one of them. What comes from
    // somewhere is known by that: another item may be to have the same name, and has its own
    // answer. The folders that are to be made are known by their names alone.
    let mut unlike: BTreeMap<&Path, &'static str> = BTreeMap::new();
    let mut unlike_folders: BTreeMap<&Path, &'static str> = BTreeMap::new();
    let mut files: BTreeMap<&Path, &Conflict> = BTreeMap::new();
    for conflict in chosen {
        let why = match (conflict.incoming_is_dir, conflict.existing_is_dir) {
            (false, false) => {
                files.insert(&conflict.source, conflict);
                continue;
            }
            (true, false) => "a file has the folder's name, and a folder does not replace a file",
            (false, true) => "a folder has its name, and a file does not replace a folder",
            (true, true) => "one of the two folders is a link, so they are not merged",
        };
        if conflict.incoming_is_dir {
            unlike_folders.insert(&conflict.destination, why);
        }
        unlike.insert(&conflict.source, why);
    }
    let covering = |unlike: &BTreeMap<&Path, &'static str>, path: &Path| {
        path.ancestors().find_map(|path| unlike.get(path).copied())
    };
    let mut planning = Planning::new(fs, journal_path, steps.iter());
    let mut out = Vec::with_capacity(steps.len() + 2 * files.len());
    // Sources that stay after all.
    let mut stay: BTreeSet<PathBuf> = BTreeSet::new();
    for step in steps {
        let why = match (&step, step.source_side_path()) {
            (Step::CopyFile { source, .. } | Step::Rename { from: source, .. }, _) => {
                covering(&unlike, source)
            }
            (_, Some(source)) => covering(&unlike, source),
            _ => covering(&unlike_folders, step.primary_path()),
        };
        if let Some(why) = why {
            if matches!(step, Step::CopyFile { .. } | Step::Rename { .. }) {
                refused.push(Skipped {
                    path: step.primary_path().to_path_buf(),
                    reason: format!("not replaced: {why}"),
                });
            }
            continue;
        }
        let source = match &step {
            Step::CopyFile { source, .. } | Step::Rename { from: source, .. } => source,
            Step::DeleteSource { source, .. } if stay.contains(source) => continue,
            _ => {
                out.push(step);
                continue;
            }
        };
        let conflict = files
            .get(source.as_path())
            .filter(|conflict| conflict.destination == step.primary_path());
        let Some(conflict) = conflict else {
            out.push(step);
            continue;
        };
        let shown = |info: &FileInfo| {
            info.identity == conflict.existing_identity
                && info.size == conflict.existing_size
                && info.times.modified == conflict.existing_modified
        };
        match planning.replace(&step, &shown) {
            Ok(steps) => out.extend(steps),
            Err(why) => {
                stay.insert(source.clone());
                refused.push(Skipped {
                    path: step.primary_path().to_path_buf(),
                    reason: format!("not replaced: {why}"),
                });
            }
        }
    }
    out.append(&mut planning.to_the_bin);
    (out, refused)
}

// ---- the run ---------------------------------------------------------------------

/// An old file that has left its name and is not in the bin.
struct Aside {
    backup: PathBuf,
    replaced: PathBuf,
    reason: String,
}

/// What one run knows of its replacements.
#[derive(Default)]
pub(super) struct Swaps {
    /// The file each temporary name is to become.
    temporaries: BTreeMap<PathBuf, PathBuf>,
    /// The copies this run has made there: their content, and the file at that moment.
    proven: BTreeMap<PathBuf, (Vec<u8>, VerifiedCopy)>,
    /// By the step that replaces them.
    aside: BTreeMap<usize, Aside>,
    /// The names of the new files that have one, by the step that gave it.
    done: BTreeMap<usize, PathBuf>,
    /// Copies at a temporary name whose sources a run before this one has deleted: what was in
    /// them when it did.
    alone: BTreeMap<PathBuf, Vec<u8>>,
    /// The step that sends a backup to the bin, by the one that makes it.
    bins: BTreeMap<usize, usize>,
    /// The other way round.
    made_by: BTreeMap<usize, usize>,
}

impl Swaps {
    pub(super) fn of<'s>(steps: impl Iterator<Item = &'s Step>) -> Swaps {
        let mut swaps = Swaps::default();
        let mut backups: BTreeMap<(FileIdentity, String), usize> = BTreeMap::new();
        let name_of = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        for (index, step) in steps.enumerate() {
            match step {
                Step::Replace {
                    destination,
                    temporary,
                    old,
                    backup,
                    ..
                } => {
                    if let Some(temporary) = temporary {
                        swaps
                            .temporaries
                            .insert(temporary.clone(), destination.clone());
                    }
                    if let Some(identity) = old.identity {
                        backups.insert((identity, name_of(backup)), index);
                    }
                }
                Step::Recycle {
                    source,
                    source_identity,
                    ..
                } => {
                    if let Some(swap) = backups.get(&(*source_identity, name_of(source))) {
                        swaps.bins.insert(*swap, index);
                        swaps.made_by.insert(index, *swap);
                    }
                }
                _ => {}
            }
        }
        swaps
    }

    pub(super) fn is_temporary(&self, path: &Path) -> bool {
        self.temporaries.contains_key(path)
    }

    /// The name the owner knows a file by.
    pub(super) fn named<'p>(&'p self, path: &'p Path) -> &'p Path {
        self.temporaries.get(path).map_or(path, PathBuf::as_path)
    }

    /// A copy that was made at a temporary name, as it was when its content was read.
    pub(super) fn made(&mut self, path: &Path, content: &[u8], copy: VerifiedCopy) {
        if self.is_temporary(path) {
            self.proven
                .insert(path.to_path_buf(), (content.to_vec(), copy));
        }
    }

    /// The replacement whose backup the step at `index` sends to the bin.
    pub(super) fn sent_by(&self, index: usize) -> Option<usize> {
        self.made_by.get(&index).copied()
    }

    /// Note an old file that a run before this one has put aside.
    pub(super) fn found_aside(&mut self, index: usize, step: &Step) {
        let Step::Replace { old, backup, .. } = step else {
            return;
        };
        let reason = if self.kept_beside(index, step) {
            "both files were to be kept, and it could not have its name back"
        } else if self.bins.contains_key(&index) {
            "it has not gone to the Recycle Bin"
        } else {
            "the Recycle Bin takes nothing from this drive"
        };
        self.aside.insert(
            index,
            Aside {
                backup: backup.clone(),
                replaced: old.path.clone(),
                reason: reason.to_string(),
            },
        );
    }

    pub(super) fn is_empty(&self) -> bool {
        self.temporaries.is_empty() && self.aside.is_empty() && self.done.is_empty()
    }

    pub(super) fn is_done(&self, index: usize) -> bool {
        self.done.contains_key(&index)
    }

    pub(super) fn finished_before(&mut self, index: usize, name: PathBuf) {
        self.done.insert(index, name);
    }

    /// Whether the new file got a name beside the old one's, which nothing is replaced by.
    fn kept_beside(&self, index: usize, step: &Step) -> bool {
        self.done
            .get(&index)
            .is_some_and(|name| !takes_the_place(step, name))
    }

    /// The copy at `temporary` is all there is of its source, and holds `content`.
    pub(super) fn left_alone(&mut self, temporary: &Path, content: &[u8]) {
        self.alone.insert(temporary.to_path_buf(), content.to_vec());
    }

    /// The end of a run: list the backups that are still there, and speak of the files that
    /// were to replace something by the names the owner knows.
    pub(super) fn report(&mut self, outcome: &mut Outcome) {
        outcome.backups.extend(
            std::mem::take(&mut self.aside)
                .into_values()
                .map(|aside| Backup {
                    path: aside.backup,
                    replaced: aside.replaced,
                    reason: aside.reason,
                }),
        );
        for item in outcome.failed.iter_mut() {
            item.path = self.named(&item.path).to_path_buf();
        }
        for item in outcome.skipped.iter_mut() {
            item.path = self.named(&item.path).to_path_buf();
        }
        for loss in outcome.losses.iter_mut() {
            loss.path = self.named(&loss.path).to_path_buf();
        }
    }
}

/// Whether a new file called `name` is where the old one of `step` was. The step's own
/// destination is another name once both files are to be kept.
fn takes_the_place(step: &Step, name: &Path) -> bool {
    matches!(step, Step::Replace { old, .. } if folded(&old.path) == folded(name))
}

/// Whether nothing is at `path` any more, and not only out of reach with its drive. `volume` is
/// that, where it is known.
pub(super) fn is_gone(fs: &mut dyn Fs, path: &Path, volume: Option<VolumeId>) -> bool {
    matches!(fs.stat(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
        && super::recycle::on_its_drive(fs, path, volume).is_ok()
}

/// The volume a replacement happens on.
pub(super) fn volume_of(step: &Step) -> Option<VolumeId> {
    match step {
        Step::Replace {
            old,
            parent_identity,
            ..
        } => old
            .identity
            .or(*parent_identity)
            .map(|identity| identity.volume),
        _ => None,
    }
}

/// One [`Step::Replace`] at work.
pub(super) struct Swap<'a> {
    pub fs: &'a mut dyn Fs,
    pub journal: &'a mut JournalWriter,
    pub outcome: &'a mut Outcome,
    pub swaps: &'a mut Swaps,
    pub index: usize,
    pub step: &'a Step,
    /// What the plan holds after it, for a name to keep both files under.
    pub spoken_for: &'a mut dyn FnMut(&Path) -> bool,
}

impl Swap<'_> {
    /// Whether the replacement can still happen, before anything is copied for it.
    pub(super) fn still_possible(&mut self) -> bool {
        let Step::Replace {
            destination, old, ..
        } = self.step
        else {
            return false;
        };
        let fits = match self.fs.stat(destination) {
            Ok(info) => unchanged(&info, old),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
        if !fits {
            fail_item(self.outcome, destination, CHANGED);
        }
        fits
    }

    /// Carry it out, from wherever a run before this one left it. The name the new file has
    /// then; `None` when it did not get there, which is reported, and the old one is back.
    pub(super) fn run(&mut self, parent: Result<(), String>, keep_both: bool) -> Option<PathBuf> {
        let name = self.attempt(parent, keep_both);
        if name.is_none() && !self.swaps.is_done(self.index) {
            self.roll_back();
        }
        name
    }

    fn attempt(&mut self, parent: Result<(), String>, keep_both: bool) -> Option<PathBuf> {
        let Step::Replace {
            source,
            source_identity,
            destination,
            temporary,
            old,
            backup,
            ..
        } = self.step
        else {
            return None;
        };
        let incoming = temporary.as_deref().unwrap_or(source);
        let ready = parent.and_then(|()| match temporary {
            Some(temporary) => self.copy_is_ready(source, temporary, destination),
            None => match self.fs.stat(source) {
                Ok(info) if info.identity == *source_identity => Ok(()),
                Ok(_) => Err("the source changed since planning".to_string()),
                Err(_) => Err("the source disappeared since planning".to_string()),
            },
        });
        if let Err(reason) = ready {
            fail_item(self.outcome, destination, &reason);
            return None;
        }
        let mut target = destination.clone();
        if keep_both || !takes_the_place(self.step, destination) {
            // The owner has thought better of it since a run was cut, or before that one.
            self.give_back();
            if self.fs.stat(destination).is_ok() {
                target = self.keep_both(destination)?;
            }
        } else {
            match self.fs.stat(destination) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    let reason = format!("the file with its name cannot be looked at: {error}");
                    fail_item(self.outcome, destination, &reason);
                    return None;
                }
                Ok(info) if unchanged(&info, old) => {
                    if !self.set_aside(destination, old, backup) {
                        return None;
                    }
                }
                Ok(_) => {
                    fail_item(self.outcome, destination, CHANGED);
                    return None;
                }
            }
        }
        if self.journal.failed() {
            return None;
        }

        if let Err(error) = self.moving(incoming, &target) {
            fail_journal(self.outcome, destination, error);
            return None;
        }
        // On the device when it returns: the source and the old file may go after this.
        let renamed = self
            .fs
            .rename_durably(incoming, &target, Patience::ForAMoment);
        if let Err(error) = renamed {
            let reason = match error.kind() {
                io::ErrorKind::AlreadyExists => TAKEN.to_string(),
                _ => format!("the new file could not take its name: {error}"),
            };
            fail_item(self.outcome, destination, &reason);
            return None;
        }
        self.swaps.done.insert(self.index, target.clone());
        // An old file whose name could not be given back is not replaced by one beside it.
        if self.swaps.aside.contains_key(&self.index)
            && !self.swaps.kept_beside(self.index, self.step)
        {
            self.outcome.replaced += 1;
        }
        if temporary.is_none() {
            self.outcome.renamed += 1;
        }
        if let Err(error) = self.moved(incoming, &target) {
            fail_journal(self.outcome, destination, error);
            return None;
        }
        Some(target)
    }

    /// The copy is on the device, is the one that was made, and holds what its source holds
    /// now: what replaces a file has to be whole.
    fn copy_is_ready(
        &mut self,
        source: &Path,
        temporary: &Path,
        destination: &Path,
    ) -> Result<(), String> {
        let read = |error: io::Error| format!("the new copy could not be read back: {error}");
        self.fs
            .flush(temporary)
            .map_err(|error| format!("the new copy could not be flushed: {error}"))?;
        let now = VerifiedCopy::read(self.fs, temporary).map_err(read)?;
        let content = match self.swaps.proven.get(temporary) {
            Some((content, copy)) if *copy == now => content.clone(),
            Some(_) => return Err("the new copy changed before it could take its name".into()),
            None => self.fs.fingerprint(temporary).map_err(read)?.0,
        };
        // Its source went when this copy was shown to hold all of it.
        if let Some(held) = self.swaps.alone.get(temporary) {
            return if *held == content {
                Ok(())
            } else {
                Err("the new copy changed after its source was deleted".to_string())
            };
        }
        let original = self
            .fs
            .fingerprint(source)
            .map_err(|error| format!("the source could not be read: {error}"))?;
        if original.0 == content {
            return Ok(());
        }
        // A volume without streams keeps only the content proper, and the loss is reported.
        let bare = parent_of(destination)
            .and_then(|folder| self.fs.volume(folder).ok())
            .is_some_and(|volume| !volume.caps.named_streams);
        let whole = bare
            && self
                .fs
                .stat(source)
                .is_ok_and(|info| info.has_alt_streams && info.size == now.size)
            && matches!(self.fs.adds_nothing(temporary, source), Ok(true));
        if whole {
            Ok(())
        } else {
            Err("the source changed while it was copied".to_string())
        }
    }

    /// Give the old file its backup name. `false` when it kept its own, and that is reported.
    fn set_aside(&mut self, destination: &Path, old: &Replaced, backup: &Path) -> bool {
        if let Err(error) = self.moving(destination, backup) {
            fail_journal(self.outcome, destination, error);
            return false;
        }
        let renamed = self
            .fs
            .rename_durably(destination, backup, Patience::ForAMoment);
        match renamed {
            Ok(()) => {}
            // It is gone, so nothing is replaced.
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && self.fs.stat(destination).is_err() =>
            {
                return true;
            }
            Err(error) => {
                let reason = format!("the file with its name could not be set aside: {error}");
                fail_item(self.outcome, destination, &reason);
                return false;
            }
        }
        self.swaps.found_aside(self.index, self.step);
        if let Err(error) = self.moved(destination, backup) {
            fail_journal(self.outcome, destination, error);
            return false;
        }
        // Someone may have been at work in it, or on its name, until the very last moment.
        if !self.fs.stat(backup).is_ok_and(|info| unchanged(&info, old)) {
            fail_item(self.outcome, destination, CHANGED);
            return false;
        }
        true
    }

    /// The new file gets a free name beside the old one's.
    fn keep_both(&mut self, destination: &Path) -> Option<PathBuf> {
        let Some(name) = keep_both_destination(self.fs, destination, self.spoken_for) else {
            fail_item(self.outcome, destination, "no free name for keep-both");
            return None;
        };
        let record = Record::Retargeted {
            step: self.index,
            from: destination.to_string_lossy().to_string(),
            to: name.to_string_lossy().to_string(),
        };
        if let Err(error) = self.journal.write_now(self.fs, &record) {
            fail_journal(self.outcome, destination, error);
            return None;
        }
        Some(name)
    }

    /// Leave things as they were before the step: the old file has its name, and no copy is
    /// left over. What cannot be put right is reported. On a dead journal nothing moves.
    pub(super) fn roll_back(&mut self) {
        self.give_back();
        self.clear_away();
    }

    /// Remove the copy at the temporary name, or report it.
    pub(super) fn clear_away(&mut self) {
        let Step::Replace {
            source,
            temporary: Some(temporary),
            ..
        } = self.step
        else {
            return;
        };
        if self.swaps.proven.remove(temporary).is_some() {
            // This run made it, and it is not a copy that anyone has.
            self.outcome.copied = self.outcome.copied.saturating_sub(1);
        }
        let cleared = !self.journal.failed() && self.clear(source, temporary)
            || is_gone(self.fs, temporary, volume_of(self.step));
        if !cleared && !self.outcome.uncertain.contains(temporary) {
            self.outcome.uncertain.push(temporary.clone());
            let record = Record::UncertainFile {
                step: self.index,
                path: temporary.to_string_lossy().to_string(),
            };
            // A failure marks the writer, and the run stops on that.
            let _ = self.journal.write_now(self.fs, &record);
        }
    }

    fn clear(&mut self, source: &Path, temporary: &Path) -> bool {
        let Some(hold) = hold_temporary(self.fs, source, temporary) else {
            return false;
        };
        // The proof that it was the job's to remove goes first, as for any partial copy.
        let noted = match hold.identity {
            Some(identity) => self.journal.write_now(
                self.fs,
                &Record::DestIdentity {
                    step: self.index - 1,
                    identity,
                },
            ),
            None => Ok(()),
        };
        if noted.is_ok() && self.fs.remove_via(&hold).is_ok() {
            return true;
        }
        self.fs.release_hold(hold);
        false
    }

    /// Bring the old file back from its backup, unless something has its name by now.
    fn give_back(&mut self) {
        let Step::Replace { old, backup, .. } = self.step else {
            return;
        };
        if self.journal.failed() || !self.swaps.aside.contains_key(&self.index) {
            return;
        }
        let back = self.moving(backup, &old.path).and_then(|()| {
            self.fs
                .rename_durably(backup, &old.path, Patience::ForAMoment)
        });
        match back {
            Ok(()) => {
                self.swaps.aside.remove(&self.index);
                // Where it is now shows without this line too.
                let _ = self.moved(backup, &old.path);
            }
            Err(error) => {
                if let Some(aside) = self.swaps.aside.get_mut(&self.index) {
                    aside.reason = match error.kind() {
                        io::ErrorKind::AlreadyExists => "another file has its name now".to_string(),
                        _ => format!("it could not be given its name back: {error}"),
                    };
                }
            }
        }
    }

    fn moving(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let record = Record::Moving {
            step: self.index,
            from: from.to_string_lossy().to_string(),
            to: to.to_string_lossy().to_string(),
        };
        self.journal.write_now(self.fs, &record)
    }

    fn moved(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let record = Record::Renamed {
            step: self.index,
            from: from.to_string_lossy().to_string(),
            to: to.to_string_lossy().to_string(),
        };
        self.journal.write_now(self.fs, &record)
    }
}

/// Hold the file at a job's temporary name to remove it: a file of its own, with nothing in it
/// that its source does not have. The name says whose it is, the content that nobody has
/// worked in it.
pub(super) fn hold_temporary(
    fs: &mut dyn Fs,
    source: &Path,
    temporary: &Path,
) -> Option<super::fs::Hold> {
    let hold = fs.hold(temporary).ok()?;
    if stands_apart(fs, source, temporary, hold.identity)
        && matches!(fs.adds_nothing(temporary, source), Ok(true))
    {
        return Some(hold);
    }
    fs.release_hold(hold);
    None
}

/// Send the backups of what has been replaced to the bin. Those that stay keep the reason.
pub(super) fn send_backups(
    fs: &mut dyn Fs,
    journal: &mut JournalWriter,
    outcome: &mut Outcome,
    swaps: &mut Swaps,
    steps: &[Step],
    blocked: &BTreeSet<VolumeId>,
    now: Instant,
) {
    let mut queue: VecDeque<usize> = VecDeque::new();
    for (swap, aside) in &mut swaps.aside {
        let (Some(name), Some(bin)) = (swaps.done.get(swap), swaps.bins.get(swap)) else {
            continue;
        };
        if !takes_the_place(&steps[*swap], name) {
            continue;
        }
        // Whatever the journal says, the old file goes only while there is a new one.
        if fs.stat(name).is_ok() {
            queue.push_back(*bin);
        } else {
            aside.reason = "the file that replaced it is not there any more".to_string();
        }
    }
    if queue.is_empty() || journal.failed() {
        return;
    }
    let sent =
        super::recycle::send_backups(fs, journal, steps, queue.clone(), blocked.clone(), now);
    outcome.recycled += sent.recycled;
    outcome.untrusted_bins.extend(sent.untrusted_bins);
    for (swap, bin) in &swaps.bins {
        let Some(aside) = swaps.aside.get_mut(swap).filter(|_| queue.contains(bin)) else {
            continue;
        };
        let source = steps[*bin].primary_path();
        let failed = sent.failed.iter().find(|failed| failed.path == source);
        let there = match fs.stat(&aside.backup) {
            Ok(_) => true,
            Err(_) if is_gone(fs, &aside.backup, volume_of(&steps[*swap])) => false,
            // Nobody can tell from here. The bin took it unless it says otherwise.
            Err(_) => failed.is_some() || journal.failed(),
        };
        if there {
            if let Some(failed) = failed {
                aside.reason = failed.reason.clone();
            }
            continue;
        }
        if let Some(failed) = failed {
            fail_item(outcome, &aside.replaced, &failed.reason);
            outcome.uncertain.push(aside.backup.clone());
        }
        swaps.aside.remove(swap);
    }
}

// ---- after a cut -----------------------------------------------------------------

/// What a journal says of one replacement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwapFacts {
    /// The old file left its name for the backup's.
    pub aside: bool,
    /// The name the new file has taken.
    pub placed: Option<PathBuf>,
    /// The name it was about to take.
    placing: Option<PathBuf>,
}

impl SwapFacts {
    /// Take in a rename of this step: one that was to come, or one that is `done`.
    pub(super) fn note(&mut self, step: &Step, from: &str, to: &str, done: bool) {
        let Step::Replace { backup, .. } = step else {
            return;
        };
        if Path::new(to) == backup {
            self.aside |= done;
        } else if Path::new(from) == backup {
            self.aside &= !done;
        } else if done {
            self.placed = Some(to.into());
        } else {
            self.placing = Some(to.into());
        }
    }

    /// Ask the disk about what the journal does not finish saying. `copy` is what it says of
    /// the copy at the temporary name: which file that is, and what was in it.
    pub(super) fn settle(
        &mut self,
        fs: &mut dyn Fs,
        step: &Step,
        copy: (Option<FileIdentity>, Option<&[u8]>),
    ) {
        let Step::Replace {
            source,
            source_identity,
            temporary,
            old,
            backup,
            ..
        } = step
        else {
            return;
        };
        let incoming = temporary.as_deref().unwrap_or(source);
        let moved = if temporary.is_some() {
            copy.0
        } else {
            *source_identity
        };
        let arrived = |fs: &mut dyn Fs, name: &Path| {
            let Ok(there) = fs.stat(name) else {
                return false;
            };
            match (moved, there.identity) {
                (Some(moved), Some(there)) => moved == there,
                (None, None) => copy.1.is_some_and(|content| {
                    fs.fingerprint(name).is_ok_and(|found| found.0 == content)
                }),
                _ => false,
            }
        };
        match (&self.placed, &self.placing) {
            // A power cut can take the rename back, whatever the journal says of it. Then the
            // new file has the name again that it came from. When it is nowhere, someone has
            // done something with it since.
            (Some(name), _) => {
                let back = match (fs.stat(incoming), moved) {
                    (Ok(info), Some(moved)) => info.identity == Some(moved),
                    // Nothing but the job uses that name, and a move takes its source along.
                    (Ok(_), None) => true,
                    (Err(_), _) => false,
                };
                if back && !arrived(fs, name) {
                    self.placed = None;
                }
            }
            (None, Some(name)) => {
                let left = matches!(
                    fs.stat(incoming),
                    Err(error) if error.kind() == io::ErrorKind::NotFound
                );
                if left && arrived(fs, name) {
                    self.placed = Some(name.clone());
                }
            }
            (None, None) => {}
        }
        // The same for the old file. Where the new one has its name, it is not that one.
        let taken = self.replaces(step);
        if fs.stat(backup).is_ok_and(|info| is_it(&info, old)) {
            self.aside = true;
        } else if !taken && fs.stat(&old.path).is_ok_and(|info| is_it(&info, old)) {
            self.aside = false;
        }
    }

    /// Whether the new file has the old one's place, and not a name beside it.
    pub(super) fn replaces(&self, step: &Step) -> bool {
        let name = self.placed.as_ref();
        name.is_some_and(|name| takes_the_place(step, name))
    }
}

/// Whether the old file is at its backup name now.
pub(super) fn in_backup(fs: &mut dyn Fs, step: &Step) -> bool {
    match step {
        Step::Replace { old, backup, .. } => fs.stat(backup).is_ok_and(|info| is_it(&info, old)),
        _ => false,
    }
}

/// What the owner's newer answers change in a job before it goes on.
pub(super) struct Reopened {
    pub found: Reconciliation,
    /// Unfinished copies of steps that are left out now: the run's own, to be cleared away.
    pub to_clear: Vec<usize>,
    /// Answers that came too late, by the name they were about.
    pub too_late: Vec<Skipped>,
}

/// Take the newer answers in. A step that was to keep both files and has not begun can replace
/// instead, one that is unfinished can be left out, and what is finished stays.
pub(super) fn reopen(
    fs: &mut dyn Fs,
    found: &Reconciliation,
    journal_path: &Path,
    decisions: &Decisions,
) -> Reopened {
    let mut found = found.clone();
    let mut to_clear = Vec::new();
    let mut too_late = Vec::new();
    const SKIPPED: &str = "destination name taken; skipped by decision";
    let is_file = |step: &Step| matches!(step, Step::CopyFile { .. } | Step::Rename { .. });

    for index in 0..found.working.len() {
        let Step::Replace {
            destination,
            temporary,
            ..
        } = &found.working[index]
        else {
            continue;
        };
        let skip = decisions.per_destination.get(destination) == Some(&ConflictChoice::Skip);
        if !skip || found.steps[index].verdict == StepVerdict::Completed {
            continue;
        }
        // The copy at the temporary name goes when the step itself is taken back.
        if temporary.is_some() {
            leave_out(&mut found, index - 1, SKIPPED);
        }
        leave_out(&mut found, index, SKIPPED);
    }

    let mut settled: BTreeSet<usize> = BTreeSet::new();
    for (index, from, to) in found.retargets.clone() {
        settled.insert(index);
        let verdict = &found.steps[index].verdict;
        // What is done stays, and what is in doubt is reported as that.
        if !matches!(
            verdict,
            StepVerdict::NotStarted | StepVerdict::OursIncomplete
        ) {
            continue;
        }
        match decisions.per_destination.get(Path::new(&from)) {
            Some(ConflictChoice::Skip) if is_file(&found.working[index]) => {
                if *verdict == StepVerdict::OursIncomplete {
                    to_clear.push(index);
                }
                leave_out(&mut found, index, SKIPPED);
            }
            Some(ConflictChoice::Skip | ConflictChoice::Replace) => too_late.push(Skipped {
                path: PathBuf::from(&from),
                reason: format!("the operation had gone on under the name {to} already"),
            }),
            _ => {}
        }
    }

    // The names that are open again.
    let mut planning = Planning::new(fs, journal_path, found.working.iter());
    let mut instead: BTreeMap<usize, Vec<Step>> = BTreeMap::new();
    let mut not_replaced: Vec<(usize, String)> = Vec::new();
    let mut earlier: BTreeSet<String> = BTreeSet::new();
    for (index, step) in found.working.iter().enumerate() {
        let name = step.primary_path();
        let by_this_job = !earlier.insert(folded(name));
        let chosen = match decisions.per_destination.get(name) {
            Some(choice) => *choice == ConflictChoice::Replace,
            None => {
                decisions.default == Some(ConflictChoice::Replace)
                    && found.taken.contains_key(name)
                    && !found.answers.contains_key(name)
            }
        };
        if !chosen
            || by_this_job
            || settled.contains(&index)
            || !is_file(step)
            || found.steps[index].verdict != StepVerdict::NotStarted
            || !matches!(found.kind, super::OpKind::Copy | super::OpKind::Move)
            || matches!(planning.fs.stat(name), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        // The answer is about what had the name when the owner was asked, unchanged. Where
        // nobody noted what that was, this may be any file.
        let asked = found.taken.get(name).copied();
        let shown = |info: &FileInfo| asked.is_some_and(|asked| asked.is_still(info));
        match planning.replace(step, &shown) {
            Ok(steps) => {
                instead.insert(index, steps);
            }
            // The new file is not to be kept beside the other one any more either.
            Err(why) => not_replaced.push((index, format!("not replaced: {why}"))),
        }
    }
    let to_the_bin = std::mem::take(&mut planning.to_the_bin);
    for (index, why) in not_replaced {
        leave_out(&mut found, index, &why);
    }
    for steps in instead.values() {
        if let Some(Step::Replace { destination, .. }) = steps.last() {
            found.taken.remove(destination);
            found.answers.remove(destination);
        }
    }
    if !instead.is_empty() {
        renumber(&mut found, &mut to_clear, instead, to_the_bin);
    }
    Reopened {
        found,
        to_clear,
        too_late,
    }
}

/// Leave the step at `index` out, and the deletion of its source with it.
fn leave_out(found: &mut Reconciliation, index: usize, reason: &str) {
    let out = StepVerdict::LeftOut {
        reason: reason.to_string(),
    };
    found.steps[index].verdict = out.clone();
    let Step::CopyFile { source, .. } = &found.working[index] else {
        return;
    };
    let deletes =
        |step: &Step| matches!(step, Step::DeleteSource { source: gone, .. } if gone == source);
    if let Some(after) = found.working[index..].iter().position(deletes) {
        found.steps[index + after].verdict = out;
    }
}

/// Put the steps of `instead` in the places of single ones, and those of `last` at the end:
/// every number that names a step moves along.
fn renumber(
    found: &mut Reconciliation,
    to_clear: &mut [usize],
    mut instead: BTreeMap<usize, Vec<Step>>,
    last: Vec<Step>,
) {
    let fresh = |step: usize| StepReconciliation::not_started(step);
    let mut places = Vec::with_capacity(found.working.len());
    let (mut plan, mut working, mut steps) = (Vec::new(), Vec::new(), Vec::new());
    let old = std::mem::take(&mut found.steps);
    let planned = std::mem::take(&mut found.plan);
    let worked = std::mem::take(&mut found.working);
    for (index, ((state, planned), worked)) in old.into_iter().zip(planned).zip(worked).enumerate()
    {
        places.push(working.len());
        match instead.remove(&index) {
            Some(new) => {
                for step in new {
                    steps.push(fresh(working.len()));
                    plan.push(step.clone());
                    working.push(step);
                }
            }
            None => {
                steps.push(StepReconciliation {
                    step: working.len(),
                    ..state
                });
                plan.push(planned);
                working.push(worked);
            }
        }
    }
    for step in last {
        steps.push(fresh(working.len()));
        plan.push(step.clone());
        working.push(step);
    }
    (found.plan, found.working, found.steps) = (plan, working, steps);
    for (step, ..) in found.retargets.iter_mut() {
        *step = places[*step];
    }
    for step in to_clear {
        *step = places[*step];
    }
    fn moved<T>(map: &mut BTreeMap<usize, T>, places: &[usize]) {
        *map = std::mem::take(map)
            .into_iter()
            .filter_map(|(step, value)| Some((*places.get(step)?, value)))
            .collect();
    }
    moved(&mut found.delete_intents, &places);
    moved(&mut found.tickets, &places);
    moved(&mut found.handed_over, &places);
}

// ---- undo ------------------------------------------------------------------------

/// Where an undo finds the old file.
pub(super) enum OldFile {
    /// Its name never changed, or it is back.
    InPlace,
    Backup,
    InBin(BinTicket),
    /// Nobody can tell, or it is gone.
    Lost(String),
}

/// Look for the old file of a replacement that `facts` describes. `sent` is the step that
/// was to take it to the bin, and the ticket if there is one.
pub(super) fn find_old(
    fs: &mut dyn Fs,
    step: &Step,
    facts: &SwapFacts,
    sent: Option<(&Step, Option<&BinTicket>)>,
) -> OldFile {
    let Step::Replace { old, backup, .. } = step else {
        return OldFile::InPlace;
    };
    if in_backup(fs, step) {
        return OldFile::Backup;
    }
    if !facts.aside || fs.stat(&old.path).is_ok_and(|info| is_it(&info, old)) {
        return OldFile::InPlace;
    }
    if let Some((_, Some(ticket))) = sent {
        return OldFile::InBin(ticket.clone());
    }
    if let (Some((Step::Recycle { source, .. }, None)), Some(identity)) = (sent, old.identity) {
        let item = RecycleItem {
            path: source.clone(),
            identity,
        };
        return match super::recycle::find(fs, &item) {
            Ok(Some(ticket)) => OldFile::InBin(ticket),
            Ok(None) => OldFile::Lost("neither beside it nor in the Recycle Bin".to_string()),
            Err(reason) => OldFile::Lost(format!("not to be found: {reason}")),
        };
    }
    OldFile::Lost(format!("no longer at {}", backup.display()))
}
