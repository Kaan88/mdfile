use crate::journal::{self, HistoryGap, Journal, Record};
use crate::memory::{LiveMemory, is_limit};
use crate::mft::{Files, Link, Mft};
use crate::private_dir::PrivateDir;
use crate::search::{Search, scan_files};
use crate::{
    snapshot,
    win::{Handle, MemoryUsage, Volume, invalid, memory_usage},
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_JOURNAL_ENTRY_DELETED, GENERIC_READ};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
use windows_sys::Win32::System::Ioctl::FSCTL_READ_USN_JOURNAL;

pub struct ReplayBudget {
    time: Duration,
    deadline: Option<Instant>,
    batches: usize,
}

impl ReplayBudget {
    pub fn for_request() -> Self {
        Self::new(Duration::from_millis(250), 4)
    }

    fn new(time: Duration, batches: usize) -> Self {
        Self {
            time,
            deadline: None,
            batches,
        }
    }

    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn begin_batch(&mut self) -> bool {
        if self.batches == 0 || self.expired() {
            return false;
        }
        self.deadline
            .get_or_insert_with(|| Instant::now() + self.time);
        self.batches -= 1;
        true
    }
}

pub struct VolumeIndex {
    pub volume: Volume,
    disk: Handle,
    pub files: Files,
    pub cursor: i64,
    pub journal_id: u64,
    pub startup: &'static str,
    pub startup_ms: u128,
    pub startup_replayed: usize,
    pub snapshot_bytes: u64,
    pub snapshot_names: usize,
    pub saved_memory: Option<MemoryUsage>,
    pub replay_stats: ReplayStats,
    search: Option<Search>,
    search_changes: BTreeSet<u64>,
    search_refused: bool,
    memory: LiveMemory,
    journal_head: i64,
    history_gap: bool,
    report_quarantine: fn(&io::Error),
    changed: bool,
}

#[derive(Default)]
pub struct ReplayStats {
    pub batches: usize,
    pub read: Duration,
    pub total: Duration,
}

fn names(letter: char) -> (String, String) {
    (format!("{letter}.index"), format!("{letter}.tmp"))
}

fn memory_names(letter: char) -> (String, String) {
    (format!("{letter}.memory"), format!("{letter}.memory.tmp"))
}

fn read_saved_memory(
    folder: &PrivateDir,
    letter: char,
    id: u64,
    cursor: i64,
    bytes: u64,
) -> io::Result<MemoryUsage> {
    let (name, _) = memory_names(letter);
    let mut file = folder.read(&name)?;
    let mut fields = [0; 40];
    file.read_exact(&mut fields)?;
    let field = |index| u64::from_le_bytes(fields[index..index + 8].try_into().unwrap());
    if field(0) != id
        || field(8) != cursor as u64
        || field(16) != bytes
        || file.read(&mut [0])? != 0
    {
        return Err(invalid("saved memory sample does not match snapshot"));
    }
    Ok(MemoryUsage {
        private_bytes: field(24) as usize,
        peak_pagefile_bytes: field(32) as usize,
    })
}

fn write_saved_memory(
    folder: &PrivateDir,
    letter: char,
    id: u64,
    cursor: i64,
    bytes: u64,
) -> io::Result<MemoryUsage> {
    let usage = memory_usage()?;
    let (name, temporary) = memory_names(letter);
    folder.remove(&temporary)?;
    let mut file = folder.create_file(&temporary)?;
    for field in [
        id,
        cursor as u64,
        bytes,
        usage.private_bytes as u64,
        usage.peak_pagefile_bytes as u64,
    ] {
        file.write_all(&field.to_le_bytes())?;
    }
    file.sync_all()?;
    folder.replace(&file, &name)?;
    Ok(usage)
}

impl VolumeIndex {
    pub fn start(
        letter: char,
        folder: &PrivateDir,
        budget: &mut ReplayBudget,
        memory: LiveMemory,
        report_quarantine: fn(&io::Error),
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Self> {
        let start = Instant::now();
        memory.require("volume startup", 8 << 20)?;
        let volume = Volume::drive(letter)?;
        let disk = Handle::open(volume.device(), GENERIC_READ, FILE_FLAG_NO_BUFFERING)?;
        let limits = snapshot::Limits::for_mft(Mft::open(&disk, memory)?.record_count());
        let (name, _) = names(letter);
        let mut index = Self {
            volume,
            disk,
            files: Files::new(),
            cursor: 0,
            journal_id: 0,
            startup: "raw-mft",
            startup_ms: 0,
            startup_replayed: 0,
            snapshot_bytes: 0,
            snapshot_names: 0,
            saved_memory: None,
            replay_stats: ReplayStats::default(),
            search: None,
            search_changes: BTreeSet::new(),
            search_refused: false,
            memory,
            journal_head: 0,
            history_gap: false,
            report_quarantine,
            changed: false,
        };
        let saved = folder.read(&name).and_then(|file| {
            let bytes = file.metadata()?.len();
            snapshot::decode(file, bytes, &index.volume, limits, memory)
        });
        match saved {
            Ok(saved) => {
                let current = journal::query(&index.disk)?;
                if current.can_replay(saved.id, saved.cursor) {
                    index.snapshot_bytes = saved.bytes;
                    index.snapshot_names = count(&saved.files);
                    index.saved_memory =
                        read_saved_memory(folder, letter, saved.id, saved.cursor, saved.bytes).ok();
                    index.journal_id = saved.id;
                    index.cursor = saved.cursor;
                    index.files = saved.files;
                    index.startup = "snapshot+replay";
                    match index.replay(current, budget, &cancelled) {
                        Ok(ReplayOutcome::Applied(replayed)) => {
                            index.startup_replayed = replayed;
                            index.startup_ms = start.elapsed().as_millis();
                            return Ok(index);
                        }
                        Ok(ReplayOutcome::Gap(_)) => {
                            index.startup = "raw-mft-replay-invalidated";
                            // This candidate never became a served index.
                            index.files = Files::new();
                            index.snapshot_bytes = 0;
                            index.snapshot_names = 0;
                            index.saved_memory = None;
                        }
                        Err(error) if is_limit(&error) => {
                            report_quarantine(&error);
                            index.startup_ms = start.elapsed().as_millis();
                            return Ok(index);
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    index.startup = "raw-mft-cursor-invalid";
                }
            }
            Err(error) if is_limit(&error) => return Err(error),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => {
                report_quarantine(&error);
                index.startup = "raw-mft-snapshot-invalid";
            }
        }
        index.rebuild(budget, &cancelled)?;
        index.startup_ms = start.elapsed().as_millis();
        Ok(index)
    }

    fn rebuild(
        &mut self,
        budget: &mut ReplayBudget,
        cancelled: &impl Fn() -> bool,
    ) -> io::Result<()> {
        // Capture the journal BEFORE the non-atomic disk scan. Re-read every changed file
        // from its full reference afterwards. Never publish a snapshot past missed events.
        let mut gaps = Vec::new();
        for _ in 0..2 {
            self.memory.require("raw MFT rebuild", 8 << 20)?;
            let before = journal::query(&self.disk)?;
            let mut files =
                Mft::open(&self.disk, self.memory)?.scan(self.memory, cancelled, |id, error| {
                    (self.report_quarantine)(&invalid(&format!(
                        "{} quarantined MFT file {id:#018x} during raw scan: {error}",
                        self.volume.root
                    )));
                })?;
            let target = journal::query(&self.disk)?;
            let mut cursor = before.next;
            let replay = Replay {
                volume: &self.volume.root,
                id: before.id,
                cursor: &mut cursor,
                files: &mut files,
                search_changes: None,
                memory: Some(self.memory),
                report_quarantine: self.report_quarantine,
            };
            let mut stats = ReplayStats::default();
            match replay.disk(target, &self.disk, budget, cancelled, &mut stats)? {
                ReplayOutcome::Applied(_) => {
                    self.memory.require("replacement MFT index", 0)?;
                    self.files = files;
                    self.search = None;
                    self.search_changes.clear();
                    self.search_refused = false;
                    self.journal_id = before.id;
                    self.cursor = cursor;
                    self.journal_head = target.next;
                    self.history_gap = false;
                    self.replay_stats = stats;
                    self.changed = true;
                    return Ok(());
                }
                ReplayOutcome::Gap(gap) => gaps.push(gap.to_string()),
            }
        }
        Err(invalid(&format!(
            "{} journal history was lost during both MFT scans ({})",
            self.volume.root,
            gaps.join(", ")
        )))
    }

    pub fn refresh(
        &mut self,
        budget: &mut ReplayBudget,
        cancelled: &impl Fn() -> bool,
    ) -> io::Result<()> {
        match self.replay(journal::query(&self.disk)?, budget, cancelled)? {
            ReplayOutcome::Applied(_) => {
                if self.search_changes.len() >= 65_536 && !self.search_refused {
                    match Search::build(&self.files, self.memory) {
                        Ok(search) => {
                            self.search = Some(search);
                            self.search_changes.clear();
                        }
                        Err(error) => {
                            self.search_refused = true;
                            return Err(error);
                        }
                    }
                }
                Ok(())
            }
            ReplayOutcome::Gap(_) => self.rebuild(budget, cancelled),
        }
    }

    fn replay(
        &mut self,
        target: Journal,
        budget: &mut ReplayBudget,
        cancelled: &impl Fn() -> bool,
    ) -> io::Result<ReplayOutcome> {
        let before = self.cursor;
        let replay = Replay {
            volume: &self.volume.root,
            id: self.journal_id,
            cursor: &mut self.cursor,
            files: &mut self.files,
            search_changes: self.search.as_ref().map(|_| &mut self.search_changes),
            memory: Some(self.memory),
            report_quarantine: self.report_quarantine,
        };
        let mut stats = ReplayStats::default();
        let result = replay.disk(target, &self.disk, budget, cancelled, &mut stats);
        if stats.batches != 0 {
            self.replay_stats = stats;
        }
        self.changed |= before != self.cursor;
        self.journal_head = target.next;
        self.history_gap = !target.can_replay(self.journal_id, self.cursor)
            || matches!(&result, Ok(ReplayOutcome::Gap(_)));
        result
    }

    pub fn save_expired_cursor(&mut self, folder: &PrivateDir) -> io::Result<()> {
        let journal = journal::query(&self.disk)?;
        let saved = self.cursor;
        self.cursor = journal.first.max(journal.lowest_valid).saturating_sub(1);
        self.changed = true;
        let result = self.save(folder);
        self.cursor = saved;
        self.changed = true;
        result
    }

    pub fn enumerate_sample(&self) -> io::Result<(u64, Vec<journal::Record>)> {
        journal::enumerate(&self.disk)
    }

    pub fn name_count(&self) -> usize {
        count(&self.files)
    }

    pub fn quarantined_count(&self) -> usize {
        self.files.values().filter(|links| links.is_empty()).count()
    }

    pub fn cursor_lag(&self) -> u64 {
        self.journal_head.saturating_sub(self.cursor).max(0) as u64
    }

    pub fn journal_head(&self) -> i64 {
        self.journal_head
    }

    pub fn history_gap(&self) -> bool {
        self.history_gap
    }

    pub fn catching_up(&self) -> bool {
        self.history_gap || self.cursor_lag() != 0
    }

    pub fn sample_head(&mut self) -> io::Result<()> {
        let journal = journal::query(&self.disk)?;
        self.journal_head = journal.next;
        self.history_gap = !journal.can_replay(self.journal_id, self.cursor);
        Ok(())
    }

    pub fn find(&mut self, needle: &str, limit: usize) -> (usize, Vec<(u64, usize)>) {
        if self.search.is_none() && !self.search_refused {
            match Search::build(&self.files, self.memory) {
                Ok(search) => self.search = Some(search),
                Err(error) => {
                    (self.report_quarantine)(&error);
                    self.search_refused = true;
                }
            }
        }
        let hits = match &self.search {
            Some(search) => search.find(&self.files, &self.search_changes, needle, limit),
            None => scan_files(&self.files, needle, limit),
        };
        (hits.total, hits.rows)
    }

    pub fn save(&mut self, folder: &PrivateDir) -> io::Result<()> {
        if !self.changed {
            return Ok(());
        }
        self.memory.require("snapshot writer", 8 << 20)?;
        let letter = self.volume.root.chars().next().unwrap();
        let (name, temporary) = names(letter);
        folder.remove(&temporary)?;
        let mut file = folder.create_file(&temporary)?;
        let limits = snapshot::Limits::for_mft(Mft::open(&self.disk, self.memory)?.record_count());
        let bytes = snapshot::encode(
            &mut file,
            &self.volume,
            self.journal_id,
            self.cursor,
            &self.files,
            limits,
        )?;
        file.sync_all()?;
        folder.replace(&file, &name)?;
        self.snapshot_bytes = bytes;
        self.snapshot_names = self.name_count();
        self.changed = false;
        match write_saved_memory(folder, letter, self.journal_id, self.cursor, bytes) {
            Ok(sample) => self.saved_memory = Some(sample),
            Err(error) => (self.report_quarantine)(&error),
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReplayOutcome {
    Applied(usize),
    Gap(HistoryGap),
}

struct Replay<'a> {
    volume: &'a str,
    id: u64,
    cursor: &'a mut i64,
    files: &'a mut Files,
    search_changes: Option<&'a mut BTreeSet<u64>>,
    memory: Option<LiveMemory>,
    report_quarantine: fn(&io::Error),
}

enum NamesError {
    Volume(io::Error),
    Record(io::Error),
}

enum NameUpdate {
    Verified(Vec<Link>),
    Quarantined { usn: i64, error: io::Error },
}

impl Replay<'_> {
    fn disk(
        self,
        target: Journal,
        disk: &Handle,
        budget: &mut ReplayBudget,
        cancelled: &impl Fn() -> bool,
        stats: &mut ReplayStats,
    ) -> io::Result<ReplayOutcome> {
        let memory = self.memory.expect("disk replay has a live budget");
        memory.require("USN journal read buffer", 2 << 20)?;
        let mut journal_buffer = vec![0; 256 * 1024];
        let mut live_mft = None;
        let start = Instant::now();
        let result = self.run(
            target,
            budget,
            cancelled,
            |cursor| {
                let start = Instant::now();
                let rows = journal::read(
                    disk,
                    FSCTL_READ_USN_JOURNAL,
                    target.id,
                    cursor,
                    journal::NAME_REASONS,
                    &mut journal_buffer,
                );
                stats.batches += 1;
                stats.read += start.elapsed();
                rows
            },
            |id| {
                if live_mft.is_none() {
                    let mft = Mft::open(disk, memory).map_err(NamesError::Volume)?;
                    let buffer = mft.record_buffer();
                    live_mft = Some((mft, buffer));
                }
                let (mft, buffer) = live_mft.as_mut().unwrap();
                mft.links(id, buffer, memory).map_err(|error| {
                    if is_limit(&error) {
                        NamesError::Volume(error)
                    } else {
                        NamesError::Record(error)
                    }
                })
            },
            || journal::query(disk),
        );
        stats.total = start.elapsed();
        result
    }

    fn run(
        mut self,
        target: Journal,
        budget: &mut ReplayBudget,
        cancelled: &impl Fn() -> bool,
        mut read: impl FnMut(i64) -> io::Result<(i64, Vec<Record>)>,
        mut names: impl FnMut(u64) -> Result<Vec<Link>, NamesError>,
        query: impl Fn() -> io::Result<Journal>,
    ) -> io::Result<ReplayOutcome> {
        if let Some(gap) = self.check(target)? {
            return Ok(ReplayOutcome::Gap(gap));
        }
        if *self.cursor == target.next {
            return Ok(ReplayOutcome::Applied(0));
        }
        let mut count = 0;
        // The old cursor is the first unread byte, and the sampled head is this pass's bound.
        // Continued writes are left for the next pass. They do not expand this pass or force a scan.
        while *self.cursor < target.next && budget.begin_batch() {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let from = *self.cursor;
            let (next, rows) = match read(from) {
                Ok(batch) => batch,
                Err(e) if e.raw_os_error() == Some(ERROR_JOURNAL_ENTRY_DELETED as i32) => {
                    return Ok(ReplayOutcome::Gap(HistoryGap::EntryDeleted {
                        cursor: from,
                    }));
                }
                Err(e) => {
                    if let Ok(observed) = query() {
                        if let Some(gap) = self.check(observed)? {
                            return Ok(ReplayOutcome::Gap(gap));
                        }
                    }
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{} reading USN journal at {from}: {e}", self.volume),
                    ));
                }
            };
            if next <= from {
                return Err(invalid(&format!(
                    "{} USN replay made no progress at {from} (returned {next})",
                    self.volume
                )));
            }
            let end = next.min(target.next);
            let mut to = end;
            let mut replacements = BTreeMap::new();
            // Journal rows are ordered by USN. Stop at the first unprocessed row if the
            // deadline expires mid-batch, and commit only the prefix whose names were handled.
            for row in rows
                .into_iter()
                .filter(|row| (from..end).contains(&row.usn))
            {
                if cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if !replacements.is_empty() && budget.expired() {
                    to = row.usn;
                    break;
                }
                let id = u64::try_from(row.file).map_err(|_| invalid("non-NTFS file reference"))?;
                if let std::collections::btree_map::Entry::Vacant(entry) = replacements.entry(id) {
                    if let Some(memory) = self.memory {
                        memory.require("USN staged name updates", 256 << 10)?;
                    }
                    entry.insert(read_names(id, row.usn, &mut names, cancelled)?);
                }
            }
            if let Some(memory) = self.memory {
                memory.require("USN file map and search overlay", 256 * replacements.len())?;
            }
            count += replacements.len();
            for (id, update) in replacements {
                if let Some(changed) = &mut self.search_changes {
                    changed.insert(id);
                }
                match update {
                    NameUpdate::Verified(links) if links.is_empty() => {
                        self.files.remove(&id);
                    }
                    NameUpdate::Verified(links) => {
                        self.files.insert(id, links);
                    }
                    NameUpdate::Quarantined { usn, error } => {
                        if !self
                            .files
                            .insert(id, Vec::new())
                            .is_some_and(|old| old.is_empty())
                        {
                            (self.report_quarantine)(&io::Error::new(
                                error.kind(),
                                format!(
                                    "{} quarantined MFT file {id:#018x} at USN {usn}: {error}",
                                    self.volume
                                ),
                            ));
                        }
                    }
                }
            }
            *self.cursor = to;
        }
        match self.check(query()?)? {
            Some(gap) => Ok(ReplayOutcome::Gap(gap)),
            None => Ok(ReplayOutcome::Applied(count)),
        }
    }

    fn check(&self, journal: Journal) -> io::Result<Option<HistoryGap>> {
        if let Some(gap) = journal.history_gap(self.id, *self.cursor) {
            return Ok(Some(gap));
        }
        if *self.cursor > journal.next {
            return Err(invalid(&format!(
                "{} saved USN {} is ahead of the head {} for journal {:#x}",
                self.volume, *self.cursor, journal.next, self.id
            )));
        }
        Ok(None)
    }
}

fn read_names(
    id: u64,
    usn: i64,
    names: &mut impl FnMut(u64) -> Result<Vec<Link>, NamesError>,
    cancelled: &impl Fn() -> bool,
) -> io::Result<NameUpdate> {
    let mut attempt = 0;
    loop {
        match names(id) {
            Ok(links) => return Ok(NameUpdate::Verified(links)),
            Err(NamesError::Volume(e)) => return Err(e),
            // The base record and extensions are separate live reads. Retry a file whose
            // records changed during those reads before hiding its names.
            Err(NamesError::Record(e)) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(NamesError::Record(_)) if attempt < 2 => {
                if cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                attempt += 1;
                sleep(Duration::from_millis(4 * attempt));
            }
            Err(NamesError::Record(error)) => {
                return Ok(NameUpdate::Quarantined { usn, error });
            }
        }
    }
}

fn count(files: &Files) -> usize {
    files.values().map(Vec::len).sum()
}
pub fn remove_data(folder: PrivateDir) -> io::Result<()> {
    for letter in 'A'..='Z' {
        let (name, temporary) = names(letter);
        folder.remove(&name)?;
        folder.remove(&temporary)?;
        let (name, temporary) = memory_names(letter);
        folder.remove(&name)?;
        folder.remove(&temporary)?;
    }
    folder.remove_directory()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn journal(next: i64) -> Journal {
        Journal {
            id: 7,
            first: 40,
            lowest_valid: 20,
            next,
        }
    }

    fn row(usn: i64) -> Record {
        Record {
            version: 2,
            file: usn as u128,
            parent: 5,
            usn,
            reason: journal::NAME_REASONS,
            attributes: 0,
            name: Vec::new(),
        }
    }

    fn file_name(name: u16) -> Vec<Link> {
        vec![Link {
            parent: 5,
            namespace: 1,
            name: vec![name].into_boxed_slice(),
        }]
    }

    #[test]
    fn heavy_writes_during_scan_replay_from_the_pre_scan_head() {
        let before_scan = journal(100);
        let mut cursor = before_scan.next;
        let mut files = Files::new();
        files.insert(5, file_name(u16::from(b'a')));
        // More distinct files were changed during the mocked raw scan than the old 250,000-ref cap.
        let after_scan = journal(before_scan.next + 270_000);
        let after_replay = Journal {
            first: after_scan.next - 100,
            next: after_scan.next + 30_000,
            ..after_scan
        };
        let next_batch = Cell::new(before_scan.next);
        let mut total = 0;
        while cursor < after_scan.next {
            let committed = cursor;
            let outcome = Replay {
                volume: "C:",
                id: before_scan.id,
                cursor: &mut cursor,
                files: &mut files,
                search_changes: None,
                memory: None,
                report_quarantine: |_| {},
            }
            .run(
                after_scan,
                &mut ReplayBudget::new(Duration::from_secs(60), 4),
                &|| false,
                |at| {
                    assert_eq!(at, next_batch.get());
                    let next = at + 2_048;
                    next_batch.set(next);
                    Ok((next, (at..next).map(row).collect()))
                },
                |id| {
                    // Ignore writes beyond this pass's head.
                    assert!(id < after_scan.next as u64);
                    Ok(if id == 100 {
                        file_name(u16::from(b'b'))
                    } else {
                        Vec::new()
                    })
                },
                || {
                    Ok(if next_batch.get() >= after_scan.next {
                        after_replay
                    } else {
                        after_scan
                    })
                },
            )
            .unwrap();
            let ReplayOutcome::Applied(count) = outcome else {
                panic!("expected retained history");
            };
            assert_eq!(cursor, (committed + 4 * 2_048).min(after_scan.next));
            total += count;
        }
        assert_eq!(total, 270_000);
        assert_eq!(cursor, after_scan.next);
        assert!(next_batch.get() > cursor);
        assert_eq!(files[&5], file_name(u16::from(b'a')));
        assert_eq!(files[&100], file_name(u16::from(b'b')));
    }

    #[test]
    fn retries_a_live_record_race_without_rebuilding() {
        let mut cursor = 100;
        let mut files = Files::new();
        let attempts = Cell::new(0);
        let outcome = Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut files,
            search_changes: None,
            memory: None,
            report_quarantine: |_| {},
        }
        .run(
            journal(102),
            &mut ReplayBudget::for_request(),
            &|| false,
            |_| Ok((104, vec![row(101)])),
            |_| {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    Err(NamesError::Record(invalid("stale FILE extension")))
                } else {
                    Ok(file_name(u16::from(b'a')))
                }
            },
            || Ok(journal(120)),
        )
        .unwrap();
        assert_eq!(attempts.get(), 2);
        assert_eq!(outcome, ReplayOutcome::Applied(1));
        assert_eq!(cursor, 102);
        assert!(files.contains_key(&101));
    }

    #[test]
    fn persistent_record_error_hides_stale_names_and_does_not_stop_other_records() {
        let mut cursor = 100;
        let mut files = Files::new();
        files.insert(103, file_name(u16::from(b'b')));
        let attempts = Cell::new(0);
        let outcome = Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut files,
            search_changes: None,
            memory: None,
            report_quarantine: |_| {},
        }
        .run(
            journal(105),
            &mut ReplayBudget::new(Duration::from_secs(60), 2),
            &|| false,
            |at| {
                Ok(if at == 100 {
                    (102, vec![row(101)])
                } else {
                    (105, vec![row(102), row(103), row(104)])
                })
            },
            |id| {
                if id == 103 {
                    attempts.set(attempts.get() + 1);
                    Err(NamesError::Record(invalid("stale FILE extension")))
                } else {
                    Ok(file_name(u16::from(b'a')))
                }
            },
            || Ok(journal(120)),
        )
        .unwrap();
        assert_eq!(outcome, ReplayOutcome::Applied(4));
        assert_eq!(cursor, 105);
        assert_eq!(attempts.get(), 3);
        assert!(files[&103].is_empty());
        assert!(!files[&104].is_empty());

        Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut files,
            search_changes: None,
            memory: None,
            report_quarantine: |_| {},
        }
        .run(
            journal(106),
            &mut ReplayBudget::for_request(),
            &|| false,
            |_| {
                Ok((
                    106,
                    vec![Record {
                        file: 103,
                        ..row(105)
                    }],
                ))
            },
            |_| Ok(file_name(u16::from(b'c'))),
            || Ok(journal(106)),
        )
        .unwrap();
        assert_eq!(files[&103], file_name(u16::from(b'c')));
    }

    #[test]
    fn exhausted_time_commits_only_the_prefix_of_a_batch() {
        let mut cursor = 100;
        let mut files = Files::new();
        let target = journal(104);
        let mut budget = ReplayBudget::new(Duration::ZERO, 4);
        let replayed = Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut files,
            search_changes: None,
            memory: None,
            report_quarantine: |_| {},
        }
        .run(
            target,
            &mut budget,
            &|| false,
            |_| Ok((104, vec![row(101), row(102), row(103)])),
            |_| Ok(file_name(u16::from(b'a'))),
            || Ok(target),
        )
        .unwrap();
        assert_eq!(replayed, ReplayOutcome::Applied(1));
        assert_eq!(cursor, 102);
        assert_eq!(files.len(), 1);
        let replayed = Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut files,
            search_changes: None,
            memory: None,
            report_quarantine: |_| {},
        }
        .run(
            target,
            &mut ReplayBudget::for_request(),
            &|| false,
            |from| {
                assert_eq!(from, 102);
                Ok((104, vec![row(102), row(103)]))
            },
            |_| Ok(file_name(u16::from(b'a'))),
            || Ok(target),
        )
        .unwrap();
        assert_eq!(replayed, ReplayOutcome::Applied(2));
        assert_eq!(cursor, 104);
        assert_eq!(files.len(), 3);
    }

    #[test]
    fn rebuilt_history_is_needed_only_when_a_cursor_is_lost() {
        for (target, gap) in [
            (
                Journal {
                    id: 8,
                    ..journal(120)
                },
                HistoryGap::NewId {
                    saved: 7,
                    current: 8,
                },
            ),
            (
                Journal {
                    first: 101,
                    ..journal(120)
                },
                HistoryGap::Trimmed {
                    cursor: 100,
                    first: 101,
                    lowest_valid: 20,
                },
            ),
            (
                Journal {
                    lowest_valid: 101,
                    ..journal(120)
                },
                HistoryGap::Trimmed {
                    cursor: 100,
                    first: 40,
                    lowest_valid: 101,
                },
            ),
        ] {
            let mut cursor = 100;
            let outcome = Replay {
                volume: "C:",
                id: 7,
                cursor: &mut cursor,
                files: &mut Files::new(),
                search_changes: None,
                memory: None,
                report_quarantine: |_| {},
            }
            .run(
                target,
                &mut ReplayBudget::for_request(),
                &|| false,
                |_| panic!("history unavailable"),
                |_| panic!("history unavailable"),
                || unreachable!(),
            )
            .unwrap();
            assert_eq!(outcome, ReplayOutcome::Gap(gap));
            assert_eq!(cursor, 100);
        }
    }

    #[test]
    fn journal_entry_deleted_is_a_gap_and_does_not_commit_the_batch() {
        let mut cursor = 100;
        let outcome = Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut Files::new(),
            search_changes: None,
            memory: None,
            report_quarantine: |_| {},
        }
        .run(
            journal(120),
            &mut ReplayBudget::for_request(),
            &|| false,
            |_| {
                Err(io::Error::from_raw_os_error(
                    ERROR_JOURNAL_ENTRY_DELETED as i32,
                ))
            },
            |_| unreachable!(),
            || unreachable!(),
        )
        .unwrap();
        assert_eq!(
            outcome,
            ReplayOutcome::Gap(HistoryGap::EntryDeleted { cursor: 100 })
        );
        assert_eq!(cursor, 100);
    }

    #[test]
    fn memory_refusal_keeps_the_last_good_map_cursor_and_overlay() {
        let mut files = Files::from([(1, Vec::new())]);
        let mut changed = BTreeSet::from([1]);
        let mut cursor = 100;
        let outcome = Replay {
            volume: "C:",
            id: 7,
            cursor: &mut cursor,
            files: &mut files,
            search_changes: Some(&mut changed),
            memory: Some(LiveMemory::reject_growth()),
            report_quarantine: |_| panic!("memory refusal is not a quarantine"),
        }
        .run(
            journal(120),
            &mut ReplayBudget::for_request(),
            &|| false,
            |_| Ok((120, vec![row(101)])),
            |_| panic!("memory must be admitted before staging names"),
            || unreachable!(),
        );
        assert!(is_limit(&outcome.unwrap_err()));
        assert_eq!(cursor, 100);
        assert_eq!(files, Files::from([(1, Vec::new())]));
        assert_eq!(changed, BTreeSet::from([1]));
    }
}
