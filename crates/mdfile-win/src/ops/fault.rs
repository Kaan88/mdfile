//! The fault-injecting wrapper for the invariant sweeps (M3 task 3, PLAN §9:
//! "the fake and the real adapter proven equivalent against the same suite").
//!
//! [`FaultFs`] wraps ANY [`Fs`] implementation, the fake and the real `WinFs`
//! alike, in a call counter with the fake's one-shot fault semantics:
//! [`FaultFs::fail_at`] fails the n-th counted call before it runs,
//! [`FaultFs::crash_at`] lets the n-th call run and then kills the wrapper, and
//! [`FaultFs::after_call`] changes the world once the n-th call has run. The
//! equivalence suite at the bottom of this file is the shared harness: one sweep
//! driver, one assertion set and one list of scenarios, run on both.
//!
//! # Arm ordering, mirrored exactly from the fake's `guarded`
//!
//! The wrapper counts the way [`FakeFs`]'s `guarded` does: the counter
//! increments before anything else, so a call the fault swallows still
//! counts and the sweep ordinals line up with the fake's own numbering.
//! `fail_at(n)`: counted call n does NOT execute on the inner; it returns
//! `io::Error::other("injected failure at call n")` — the fake's text,
//! verbatim, so suites can match on it. The arm is one-shot: it fires once
//! and is taken; arming again replaces it. Every counted trait call passes
//! through the same counter, journal calls included (the journal shares the
//! fault surface). [`Fs::release_hold`] neither counts nor can fail, exactly
//! as on the fake. A test at the bottom proves the equivalence on the
//! ordinal level: `fail_at(n)` on the wrapper and `fail_at(n)` on a bare
//! [`FakeFs`] produce identical results and identical final counters.
//!
//! # The crash model, honestly
//!
//! The fake's crash is "the call executed, then the process died: the next
//! observations happen in a fresh process". A wrapper cannot restart a
//! process, so [`FaultFs::crash_at`] models the dead process inside this
//! one: the armed call n executes on the inner (its result passes through),
//! and from call n+1 on every call through the wrapper fails with
//! `"the process crashed at call n"`. Refused calls are not counted (the
//! counter died with the process), and [`Fs::release_hold`] is refused with
//! them — a dead process makes no calls, and holds die with it. The
//! post-crash state is observed on the INNER: the test drops the wrapper and
//! reads the inner directly, which is exactly the world at call n, no call
//! past n having reached it (a test asserts that). With a [`FakeFs`] inner
//! the test then applies the fake's own [`FakeFs::crash`] as the power-loss
//! stand-in — the wrapper cannot reach the inherent method through
//! `dyn Fs` — and [`FakeFs::crash_torn_journal`] composes for the torn-tail
//! leg. On a real adapter this crash model is ONLY meaningful inside a
//! spawned child process (task 9's real-filesystem acceptance); there is no
//! `abort` in library code here.
//!
//! Two deliberate differences from the fake's own crash arm, recorded:
//! the fake runs its crash immediately after the armed call and its engine
//! keeps running OVER the collapsed state (its suite does not assert that
//! outcome); the wrapper's dead process refuses everything instead, so the
//! same "the run continues" artifact shows up as errors — crash-leg outcomes
//! are therefore not asserted here either. And the fake suppresses its crash
//! when the armed call itself errored (`op(self)?` in `guarded`); the
//! wrapper's crash fires unconditionally, because a real power loss does not
//! consult the return value. On the clean-success scenarios both suites
//! sweep, the two never differ.
//!
//! # Honest gaps
//!
//! - [`FaultFs`] is a wrapper, not a storage implementation: it owns nothing
//!   and stores nothing; every observation outside a live run goes through
//!   the inner.
//! - The shared driver asserts through the [`Fs`] trait only (`stat`,
//!   `fingerprint`, `read_dir`, `journal_read`): no implementation-private
//!   introspection. What that costs: hold leaks are asserted only in the
//!   equivalence test's `Ok` arms, which have the concrete fake at hand.
//! - A machine with one volume still runs the cross-volume scenarios, through a
//!   test wrapper that gives the destination folder a volume id of its own. That
//!   takes the engine down its copy, verify and delete path on the real disk; a
//!   real second volume is used as well where the machine has one.
//! - The journal is read the same-process way (`read_journal`), matching
//!   mdfile-core's sweeps. After a crash the inner's pending lines are gone
//!   by its crash model, so what `journal_read` returns is what a fresh
//!   process would see.

use std::io;
use std::path::{Path, PathBuf};

use mdfile_core::ops::{
    Attrs, Bin, BinFault, BinRoom, BinTicket, ContentFingerprint, CopyProgress, DirEntry,
    FileIdentity, FileInfo, Fs, Hold, Patience, RecycleItem, Recycled, Times, VolumeInfo,
};

/// The one-shot fault an arm holds; only one arm is active at a time, and
/// arming again replaces it (the fake's `arm` field semantics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    /// The counted call fails before executing anything on the inner.
    Fail(usize),
    /// The counted call executes on the inner, then the wrapper is dead.
    Crash(usize),
}

/// A call-counting fault wrapper over any [`Fs`] implementation: the fake's
/// `fail_at`/`crash_at` semantics for the sweep suite, so the same sweeps run
/// against the fake and the real adapter alike (module documentation has the
/// full arm and crash models).
///
/// The wrapper implements [`Fs`] itself, so an [`mdfile_core::ops::Engine`]
/// drives it unaware; the inner never sees a call the wrapper refused. The
/// fixture arms the wrapper, the engine runs against it, the test then
/// disarms ([`FaultFs::disarm`]), drops the wrapper and observes the inner.
pub struct FaultFs<'a> {
    inner: &'a mut dyn Fs,
    /// Counted calls so far: every trait call but [`Fs::release_hold`],
    /// including a call an injected failure swallowed.
    calls: usize,
    arm: Option<Arm>,
    /// The call the crash fired on; the wrapper refuses everything after it.
    crashed_at: Option<usize>,
    /// What happens to the world once this call has run.
    after: Option<(usize, &'a mut dyn FnMut())>,
    /// The calls that deleted a file.
    remove_via_calls: Vec<usize>,
}

impl<'a> FaultFs<'a> {
    /// Wrap `inner`; the counter starts at zero, no arm is set.
    pub fn new(inner: &'a mut dyn Fs) -> Self {
        FaultFs {
            inner,
            calls: 0,
            arm: None,
            crashed_at: None,
            after: None,
            remove_via_calls: Vec::new(),
        }
    }

    /// Run `change` once counted call `call` has completed, whatever it answered:
    /// the fake's `mutate_at`, for a world the inner cannot reach into.
    pub fn after_call(&mut self, call: usize, change: &'a mut dyn FnMut()) {
        self.after = Some((call, change));
    }

    /// The counted calls at which [`Fs::remove_via`] ran, as on the fake.
    pub fn remove_via_calls(&self) -> &[usize] {
        &self.remove_via_calls
    }

    /// Arm a one-shot failure at counted call `call`: that call then fails
    /// with `io::Error::other("injected failure at call n")` before running
    /// anything on the inner. Arming again replaces the arm (the fake's
    /// semantics).
    pub fn fail_at(&mut self, call: usize) {
        self.arm = Some(Arm::Fail(call));
    }

    /// Arm a one-shot crash at counted call `call`: that call executes on the
    /// inner (its result passes through), then the wrapper is dead — every
    /// later call fails with `"the process crashed at call n"` and
    /// [`Fs::release_hold`] is refused with them. See the module
    /// documentation for what this honestly models and what it does not.
    pub fn crash_at(&mut self, call: usize) {
        self.arm = Some(Arm::Crash(call));
    }

    /// Take back an armed fault. A fired crash is permanent: a dead process
    /// does not come back by disarming.
    pub fn disarm(&mut self) {
        self.arm = None;
    }

    /// How many counted [`Fs`] calls have been made so far — the same
    /// numbering [`FakeFs::calls`] uses, so sweep ordinals line up.
    pub fn calls(&self) -> usize {
        self.calls
    }

    /// The call the crash fired on, if it fired.
    pub fn crashed(&self) -> Option<usize> {
        self.crashed_at
    }

    /// Every counted, faulted call goes through here, ordered exactly like
    /// the fake's `guarded`: count first, then the arm.
    fn guarded<T>(&mut self, op: impl FnOnce(&mut dyn Fs) -> io::Result<T>) -> io::Result<T> {
        if let Some(at) = self.crashed_at {
            // A crashed process makes no calls, not even counted ones.
            return Err(io::Error::other(format!(
                "the process crashed at call {at}"
            )));
        }
        self.calls += 1;
        let call = self.calls;
        let out = match self.arm {
            Some(Arm::Fail(n)) if n == call => {
                self.arm = None;
                // The fake's text, verbatim: the sweeps match on it.
                Err(io::Error::other(format!("injected failure at call {call}")))
            }
            Some(Arm::Crash(n)) if n == call => {
                self.arm = None;
                // The call executes, either result passes through, then the
                // process dies (module documentation: unconditionally, unlike
                // the fake's own crash arm, which suppresses on the call's
                // own error — the two never differ on a clean-success sweep).
                let out = op(&mut *self.inner);
                self.crashed_at = Some(call);
                out
            }
            _ => op(&mut *self.inner),
        };
        if let Some((_, change)) = self.after.take_if(|(at, _)| *at == call) {
            change();
        }
        out
    }
}

/// Every disk call, counted and guarded — the journal included, so a fault
/// hits the journal and the disk alike (the trait's own contract).
impl Fs for FaultFs<'_> {
    /// Its own, over the inner's; asking is no disk call and is not counted.
    fn bin(&mut self) -> Option<&mut dyn Bin> {
        if self.inner.bin().is_some() {
            Some(self)
        } else {
            None
        }
    }

    fn stat(&mut self, path: &Path) -> io::Result<FileInfo> {
        self.guarded(|inner| inner.stat(path))
    }

    fn read_dir(&mut self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.guarded(|inner| inner.read_dir(path))
    }

    fn volume(&mut self, path: &Path) -> io::Result<VolumeInfo> {
        self.guarded(|inner| inner.volume(path))
    }

    fn final_path(&mut self, path: &Path) -> io::Result<PathBuf> {
        self.guarded(|inner| inner.final_path(path))
    }

    fn fingerprint(&mut self, path: &Path) -> io::Result<ContentFingerprint> {
        self.guarded(|inner| inner.fingerprint(path))
    }

    fn create_dir(&mut self, path: &Path) -> io::Result<Option<FileIdentity>> {
        self.guarded(|inner| inner.create_dir(path))
    }

    fn copy_file(
        &mut self,
        source: &Path,
        destination: &Path,
        progress: &mut dyn CopyProgress,
    ) -> io::Result<()> {
        self.guarded(|inner| inner.copy_file(source, destination, progress))
    }

    fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.rename_noreplace(from, to))
    }

    fn rename_durably(&mut self, from: &Path, to: &Path, patience: Patience) -> io::Result<()> {
        self.guarded(|inner| inner.rename_durably(from, to, patience))
    }

    fn flush(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.flush(path))
    }

    fn hold(&mut self, path: &Path) -> io::Result<Hold> {
        self.guarded(|inner| inner.hold(path))
    }

    fn hold_to_read(&mut self, path: &Path) -> io::Result<Hold> {
        self.guarded(|inner| inner.hold_to_read(path))
    }

    fn remove_via(&mut self, hold: &Hold) -> io::Result<()> {
        self.remove_via_calls.push(self.calls + 1);
        self.guarded(|inner| inner.remove_via(hold))
    }

    /// Not counted (releasing cannot fail) — the fake's rule. A crashed
    /// wrapper refuses it: a dead process makes no calls, and the holds die
    /// with it (the inner's crash model clears them for the fresh process).
    fn release_hold(&mut self, hold: Hold) {
        if self.crashed_at.is_none() {
            self.inner.release_hold(hold);
        }
    }

    fn remove_dir_if_empty(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.remove_dir_if_empty(path))
    }

    fn set_dir_info(&mut self, path: &Path, times: Times, attrs: Attrs) -> io::Result<()> {
        self.guarded(|inner| inner.set_dir_info(path, times, attrs))
    }

    fn journal_open(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.journal_open(path))
    }

    fn adds_nothing(&mut self, partial: &Path, source: &Path) -> io::Result<bool> {
        self.guarded(|fs| fs.adds_nothing(partial, source))
    }

    fn journal_claim(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.journal_claim(path))
    }

    fn journal_append(&mut self, path: &Path, line: &[u8]) -> io::Result<()> {
        self.guarded(|inner| inner.journal_append(path, line))
    }

    fn journal_flush(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.journal_flush(path))
    }

    fn journal_read(&mut self, path: &Path) -> io::Result<Vec<Vec<u8>>> {
        self.guarded(|inner| inner.journal_read(path))
    }
}

fn no_bin() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "the inner has no Recycle Bin")
}

/// The Recycle Bin's calls, counted and guarded like the disk's.
impl Bin for FaultFs<'_> {
    fn bin_room(&mut self, path: &Path) -> io::Result<BinRoom> {
        self.guarded(|inner| inner.bin().ok_or_else(no_bin)?.bin_room(path))
    }

    fn recycle(
        &mut self,
        items: &[RecycleItem],
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Recycled>, BinFault> {
        let mut answer = None;
        let sent = self.guarded(|inner| {
            answer = Some(inner.bin().ok_or_else(no_bin)?.recycle(items, go_on));
            Ok(())
        });
        // Without an answer the inner was never asked.
        answer.unwrap_or_else(|| {
            let why = sent.map_or_else(|error| error.to_string(), |()| String::new());
            Err(BinFault::NotSent(why))
        })
    }

    fn find_recycled(&mut self, item: &RecycleItem) -> io::Result<Option<BinTicket>> {
        self.guarded(|inner| inner.bin().ok_or_else(no_bin)?.find_recycled(item))
    }

    fn in_bin(&mut self, ticket: &BinTicket) -> io::Result<bool> {
        self.guarded(|inner| inner.bin().ok_or_else(no_bin)?.in_bin(ticket))
    }

    fn restore(&mut self, ticket: &BinTicket, to: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.bin().ok_or_else(no_bin)?.restore(ticket, to))
    }

    fn clear_record(&mut self, ticket: &BinTicket) -> io::Result<()> {
        self.guarded(|inner| inner.bin().ok_or_else(no_bin)?.clear_record(ticket))
    }
}

// ---- the equivalence suite ----
//
// One sweep driver, one assertion set and one list of scenarios, run on
// mdfile-core's [`FakeFs`] and on `WinFs`: "the fake and the real adapter proven
// equivalent against the same suite" (PLAN §9 task 3).
#[cfg(test)]
mod tests {
    use super::*;
    use mdfile_core::ops::journal::JournalEntry;
    use mdfile_core::ops::{
        ConflictChoice, Decisions, Engine, FAT32, FakeFs, ItemOutcome, JournalLine, NTFS, OpKind,
        Outcome, Record, Request, RunError, Step, UndoError, VolumeId, read_journal, retarget_from,
        run::RunAll, undo,
    };
    use std::collections::BTreeMap;
    use std::time::Instant;

    // ---- fixtures (ported from mdfile-core's sweeps; fake leg only) ----

    fn seed_source(fake: &mut FakeFs) {
        fake.create_dir("C:/src");
        fake.write_file("C:/src/f1.txt", b"alpha".to_vec());
        fake.write_file("C:/src/f2.txt", b"beta".to_vec());
        fake.add_stream("C:/src/f2.txt", "extra", b"alt".to_vec());
        fake.create_dir("C:/src/empty");
        fake.create_dir("C:/src/sub");
        fake.write_file("C:/src/sub/s1.txt", b"gamma".to_vec());
        fake.create_dir("C:/src/sub/deep");
        fake.write_file("C:/src/sub/deep/d1.txt", b"delta".to_vec());
        fake.set_times(
            "C:/src/sub",
            Times {
                created: 1_100,
                modified: 1_200,
            },
        );
        fake.set_times(
            "C:/src/sub/deep",
            Times {
                created: 2_100,
                modified: 2_200,
            },
        );
        fake.set_attrs("C:/src/sub", Attrs::HIDDEN);
        fake.set_attrs("C:/src/sub/deep", Attrs::READONLY);
        fake.set_attrs("C:/src/sub/s1.txt", Attrs::READONLY);
        fake.add_stream("C:/src/sub/deep/d1.txt", "note", b"nested".to_vec());
        fake.write_file("C:/src/again/f1.txt", b"second".to_vec());
        fake.write_file("C:/src/again/sentinel.txt", b"unwanted".to_vec());
    }

    fn fake_copy_fixture() -> FakeFs {
        let mut fake = FakeFs::new();
        fake.mount("C:", NTFS, 1_000_000_000);
        fake.mount("J:", NTFS, 1_000_000);
        seed_source(&mut fake);
        fake.create_dir("C:/dst");
        fake.write_file("C:/dst/sentinel.txt", b"keep me".to_vec());
        fake
    }

    fn fake_move_cross_fixture() -> FakeFs {
        let mut fake = FakeFs::new();
        fake.mount("C:", NTFS, 1_000_000_000);
        fake.mount("D:", NTFS, 1_000_000_000);
        fake.mount("J:", NTFS, 1_000_000);
        seed_source(&mut fake);
        fake.create_dir("D:/dst");
        fake.write_file("D:/dst/sentinel.txt", b"keep me".to_vec());
        fake
    }

    // ---- one volume standing in for two ----

    /// Gives everything under `apart` a volume id of its own, so the engine takes its
    /// cross-volume path with one real volume underneath.
    struct SplitVolume<F> {
        inner: F,
        apart: PathBuf,
    }

    impl<F> SplitVolume<F> {
        fn new(inner: F, apart: &str) -> Self {
            SplitVolume {
                inner,
                apart: PathBuf::from(apart),
            }
        }

        fn is_apart(&self, path: &Path) -> bool {
            path.starts_with(&self.apart)
        }
    }

    /// The same file under the other id; doing it twice changes nothing.
    fn other_volume(identity: FileIdentity) -> FileIdentity {
        FileIdentity {
            volume: VolumeId(!identity.volume.0),
            file: identity.file,
        }
    }

    struct OtherVolumeProgress<'a>(&'a mut dyn CopyProgress);

    impl CopyProgress for OtherVolumeProgress<'_> {
        fn destination_identity(&mut self, identity: FileIdentity) {
            self.0.destination_identity(other_volume(identity));
        }
        fn journal_line(&mut self) -> Option<JournalLine> {
            self.0.journal_line()
        }
        fn journal_written(&mut self, result: io::Result<()>) {
            self.0.journal_written(result);
        }
        fn progress(&mut self, copied: u64, total: u64) {
            self.0.progress(copied, total);
        }
        fn lost(&mut self, what: &str) {
            self.0.lost(what);
        }
        fn flow(&mut self) -> mdfile_core::ops::Flow {
            self.0.flow()
        }
    }

    impl<F: Fs> Fs for SplitVolume<F> {
        fn stat(&mut self, path: &Path) -> io::Result<FileInfo> {
            let mut info = self.inner.stat(path)?;
            if self.is_apart(path) {
                info.identity = info.identity.map(other_volume);
            }
            Ok(info)
        }
        fn read_dir(&mut self, path: &Path) -> io::Result<Vec<DirEntry>> {
            let mut entries = self.inner.read_dir(path)?;
            for entry in &mut entries {
                if self.is_apart(&path.join(&entry.name)) {
                    entry.info.identity = entry.info.identity.map(other_volume);
                }
            }
            Ok(entries)
        }
        fn volume(&mut self, path: &Path) -> io::Result<VolumeInfo> {
            let mut volume = self.inner.volume(path)?;
            if self.is_apart(path) {
                volume.id = VolumeId(!volume.id.0);
            }
            Ok(volume)
        }
        fn final_path(&mut self, path: &Path) -> io::Result<PathBuf> {
            self.inner.final_path(path)
        }
        fn fingerprint(&mut self, path: &Path) -> io::Result<ContentFingerprint> {
            self.inner.fingerprint(path)
        }
        fn create_dir(&mut self, path: &Path) -> io::Result<Option<FileIdentity>> {
            let identity = self.inner.create_dir(path)?;
            Ok(if self.is_apart(path) {
                identity.map(other_volume)
            } else {
                identity
            })
        }
        fn copy_file(
            &mut self,
            source: &Path,
            destination: &Path,
            progress: &mut dyn CopyProgress,
        ) -> io::Result<()> {
            if self.is_apart(destination) {
                self.inner
                    .copy_file(source, destination, &mut OtherVolumeProgress(progress))
            } else {
                self.inner.copy_file(source, destination, progress)
            }
        }
        fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
            assert_eq!(
                self.is_apart(from),
                self.is_apart(to),
                "a rename from one volume to another"
            );
            self.inner.rename_noreplace(from, to)
        }
        fn rename_durably(&mut self, from: &Path, to: &Path, patience: Patience) -> io::Result<()> {
            assert_eq!(
                self.is_apart(from),
                self.is_apart(to),
                "a rename from one volume to another"
            );
            self.inner.rename_durably(from, to, patience)
        }
        fn flush(&mut self, path: &Path) -> io::Result<()> {
            self.inner.flush(path)
        }
        fn hold(&mut self, path: &Path) -> io::Result<Hold> {
            let mut hold = self.inner.hold(path)?;
            if self.is_apart(path) {
                hold.identity = hold.identity.map(other_volume);
            }
            Ok(hold)
        }
        fn hold_to_read(&mut self, path: &Path) -> io::Result<Hold> {
            let mut hold = self.inner.hold_to_read(path)?;
            if self.is_apart(path) {
                hold.identity = hold.identity.map(other_volume);
            }
            Ok(hold)
        }
        fn remove_via(&mut self, hold: &Hold) -> io::Result<()> {
            self.inner.remove_via(hold)
        }
        fn release_hold(&mut self, hold: Hold) {
            self.inner.release_hold(hold);
        }
        fn remove_dir_if_empty(&mut self, path: &Path) -> io::Result<()> {
            self.inner.remove_dir_if_empty(path)
        }
        fn set_dir_info(&mut self, path: &Path, times: Times, attrs: Attrs) -> io::Result<()> {
            self.inner.set_dir_info(path, times, attrs)
        }
        fn journal_open(&mut self, path: &Path) -> io::Result<()> {
            self.inner.journal_open(path)
        }
        fn adds_nothing(&mut self, partial: &Path, source: &Path) -> io::Result<bool> {
            self.inner.adds_nothing(partial, source)
        }
        fn journal_claim(&mut self, path: &Path) -> io::Result<()> {
            self.inner.journal_claim(path)
        }
        fn journal_append(&mut self, path: &Path, line: &[u8]) -> io::Result<()> {
            self.inner.journal_append(path, line)
        }
        fn journal_flush(&mut self, path: &Path) -> io::Result<()> {
            self.inner.journal_flush(path)
        }
        fn journal_read(&mut self, path: &Path) -> io::Result<Vec<Vec<u8>>> {
            self.inner.journal_read(path)
        }
    }

    // ---- the scenarios (implementation-agnostic) ----

    /// Where one fixture keeps things. Paths are strings with forward slashes in what
    /// a scenario adds to them, which both implementations take.
    struct Roots {
        src: String,
        dst: String,
        journal: String,
        undo_journal: String,
    }

    impl Roots {
        fn fake(dst: &str) -> Self {
            Roots {
                src: "C:/src".to_string(),
                dst: dst.to_string(),
                journal: "J:/ops/1.journal".to_string(),
                undo_journal: "J:/ops/2.journal".to_string(),
            }
        }
    }

    /// One sweep scenario: the engine request, what must survive, and where
    /// the run writes.
    struct Scenario {
        name: &'static str,
        kind: OpKind,
        request: Request,
        /// The answer to every name that is taken.
        taken: ConflictChoice,
        /// Folders of the source tree that only lose a file of theirs: that moves their
        /// date, and Windows' own undo does not bring it back either.
        worked_in: &'static [&'static str],
        /// The source tree, which undo must bring back exactly.
        source_dir: String,
        /// Source files whose bytes must survive every failure prefix,
        /// unless the durable journal proves a move took them.
        watch_sources: Vec<String>,
        /// A pre-existing file that must never change.
        sentinel: String,
        /// The files a finished run places at the destination.
        expected_dest: Vec<String>,
        /// The destination directory, for the child-enumeration checks.
        dest_dir: String,
        /// The journal the run writes, and the one its undo writes.
        journal_path: String,
        undo_journal_path: String,
    }

    /// The scenario `kind` on `source`, both named from the source tree's root.
    fn scenario(
        roots: &Roots,
        name: &'static str,
        kind: OpKind,
        source: &str,
        placed: &[&str],
    ) -> Scenario {
        scenario_of(roots, name, kind, &[source], placed)
    }

    fn scenario_of(
        roots: &Roots,
        name: &'static str,
        kind: OpKind,
        sources: &[&str],
        placed: &[&str],
    ) -> Scenario {
        let sources = sources
            .iter()
            .map(|source| PathBuf::from(format!("{}/{source}", roots.src)))
            .collect();
        let destination_dir = PathBuf::from(&roots.dst);
        Scenario {
            name,
            kind,
            request: match kind {
                OpKind::Copy => Request::Copy {
                    sources,
                    destination_dir,
                },
                _ => Request::Move {
                    sources,
                    destination_dir,
                },
            },
            taken: ConflictChoice::Skip,
            worked_in: &[],
            source_dir: roots.src.clone(),
            watch_sources: [
                "f1.txt",
                "f2.txt",
                "sub/s1.txt",
                "sub/deep/d1.txt",
                "again/f1.txt",
                "again/sentinel.txt",
            ]
            .iter()
            .map(|file| format!("{}/{file}", roots.src))
            .collect(),
            sentinel: format!("{}/sentinel.txt", roots.dst),
            expected_dest: placed
                .iter()
                .map(|file| format!("{}/{file}", roots.dst))
                .collect(),
            dest_dir: roots.dst.clone(),
            journal_path: roots.journal.clone(),
            undo_journal_path: roots.undo_journal.clone(),
        }
    }

    fn copy_file(roots: &Roots) -> Scenario {
        scenario(
            roots,
            "sweep_copy_file",
            OpKind::Copy,
            "f1.txt",
            &["f1.txt"],
        )
    }

    /// A hidden folder with a read-only folder in it, a read-only file and a file
    /// with an alternate stream.
    fn copy_folder(roots: &Roots) -> Scenario {
        scenario(
            roots,
            "sweep_copy_folder",
            OpKind::Copy,
            "sub",
            &["sub/s1.txt", "sub/deep/d1.txt"],
        )
    }

    fn move_file(roots: &Roots) -> Scenario {
        scenario(
            roots,
            "sweep_move_file",
            OpKind::Move,
            "f2.txt",
            &["f2.txt"],
        )
    }

    fn move_folder(roots: &Roots) -> Scenario {
        scenario(
            roots,
            "sweep_move_folder",
            OpKind::Move,
            "sub",
            &["sub/s1.txt", "sub/deep/d1.txt"],
        )
    }

    /// One name is taken at the destination and skipped; the rest goes ahead.
    fn one_skipped(roots: &Roots, kind: OpKind) -> Scenario {
        scenario_of(
            roots,
            "sweep_one_skipped",
            kind,
            &["again/sentinel.txt", "f2.txt", "sub"],
            &["f2.txt", "sub/s1.txt", "sub/deep/d1.txt"],
        )
    }

    /// Two sources of one name that both stay.
    fn same_names(roots: &Roots, kind: OpKind) -> Scenario {
        Scenario {
            taken: ConflictChoice::KeepBoth,
            worked_in: &["again"],
            ..scenario_of(
                roots,
                "sweep_same_names",
                kind,
                &["f1.txt", "again/f1.txt"],
                &["f1.txt", "f1 (2).txt"],
            )
        }
    }

    /// The name that [`one_skipped`] leaves alone is replaced: the sentinel makes way for
    /// another file, and has to be found beside it, for this suite's volumes have no bin.
    fn one_replaced(roots: &Roots, kind: OpKind) -> Scenario {
        Scenario {
            taken: ConflictChoice::Replace,
            worked_in: &["again"],
            ..scenario_of(
                roots,
                "sweep_one_replaced",
                kind,
                &["again/sentinel.txt", "f2.txt", "sub"],
                &["sentinel.txt", "f2.txt", "sub/s1.txt", "sub/deep/d1.txt"],
            )
        }
    }

    /// The same without anything that FAT cannot keep.
    fn one_replaced_on_fat(roots: &Roots) -> Scenario {
        Scenario {
            taken: ConflictChoice::Replace,
            ..scenario_of(
                roots,
                "sweep_one_replaced_on_fat",
                OpKind::Copy,
                &["again/sentinel.txt", "f1.txt"],
                &["sentinel.txt", "f1.txt"],
            )
        }
    }

    fn between_volumes(roots: &Roots) -> Vec<Scenario> {
        vec![
            move_file(roots),
            move_folder(roots),
            one_skipped(roots, OpKind::Move),
            same_names(roots, OpKind::Move),
            one_replaced(roots, OpKind::Move),
        ]
    }

    fn rename(roots: &Roots, name: &'static str, new_name: &str) -> Scenario {
        Scenario {
            kind: OpKind::Rename,
            request: Request::Rename {
                path: PathBuf::from(format!("{}/f1.txt", roots.src)),
                new_name: new_name.to_string(),
            },
            sentinel: format!("{}/f2.txt", roots.src),
            expected_dest: vec![format!("{}/{new_name}", roots.src)],
            dest_dir: roots.src.clone(),
            ..scenario(roots, name, OpKind::Move, "f1.txt", &[])
        }
    }

    /// Every scenario that stays on one volume.
    fn same_volume_scenarios(roots: &Roots) -> Vec<Scenario> {
        vec![
            copy_file(roots),
            copy_folder(roots),
            move_file(roots),
            move_folder(roots),
            one_skipped(roots, OpKind::Copy),
            same_names(roots, OpKind::Copy),
            one_replaced(roots, OpKind::Copy),
            one_replaced(roots, OpKind::Move),
            rename(roots, "sweep_rename", "renamed.txt"),
            rename(roots, "sweep_case_only_rename", "F1.TXT"),
        ]
    }

    fn skip_decisions() -> Decisions {
        Decisions {
            default: Some(ConflictChoice::Skip),
            ..Decisions::default()
        }
    }

    /// One engine run against any [`Fs`], the way the suites drive it.
    fn run_on(fs: &mut dyn Fs, scenario: &Scenario) -> Result<Outcome, RunError> {
        let decisions = Decisions {
            default: Some(scenario.taken),
            ..Decisions::default()
        };
        Engine::new(fs).execute_request(
            &scenario.request,
            &decisions,
            Path::new(&scenario.journal_path),
            Instant::now(),
            &mut RunAll,
        )
    }

    // ---- trait-only observation helpers ----

    /// A file's current fingerprint; `None` when absent or unreadable.
    fn fingerprint_of(fs: &mut dyn Fs, path: &Path) -> Option<ContentFingerprint> {
        fs.fingerprint(path).ok()
    }

    /// A directory's direct children, sorted (the real adapter's enumeration
    /// order is the OS's, not the fake's).
    fn child_names(fs: &mut dyn Fs, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = fs
            .read_dir(Path::new(dir))
            .unwrap_or_default()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        names.sort();
        names
    }

    /// The journal's records, same-process (`read_journal`), empty when the
    /// journal does not exist.
    fn records_of(fs: &mut dyn Fs, journal_path: &Path) -> Vec<JournalEntry> {
        read_journal(fs, journal_path).unwrap_or_default()
    }

    /// Everything about one entry that an operation has to keep.
    #[derive(Clone, Debug, PartialEq)]
    struct Kept {
        attrs: Attrs,
        times: Times,
        /// `None` for a folder.
        print: Option<ContentFingerprint>,
    }

    /// A replaced file's name without the number it was given: a name the disk would
    /// not answer for is passed over for the next one.
    fn without_number(name: &str) -> String {
        const MARK: &str = " (replaced ";
        match name.split_once(MARK) {
            Some((stem, rest)) if rest.get(6..7) == Some(")") => {
                format!("{stem}{MARK}#{}", &rest[6..])
            }
            _ => name.to_string(),
        }
    }

    /// Everything under `root`, by its path from there. `root` itself is left out:
    /// its own date moves whenever a child comes or goes.
    fn tree_of(fs: &mut dyn Fs, root: &str) -> BTreeMap<String, Kept> {
        fn walk(fs: &mut dyn Fs, dir: &Path, prefix: &str, tree: &mut BTreeMap<String, Kept>) {
            let entries = fs
                .read_dir(dir)
                .unwrap_or_else(|error| panic!("listing {}: {error}", dir.display()));
            for entry in entries {
                let path = dir.join(&entry.name);
                let name = format!("{prefix}{}", without_number(&entry.name));
                let info = fs
                    .stat(&path)
                    .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
                let print = (!info.is_dir()).then(|| {
                    fs.fingerprint(&path)
                        .unwrap_or_else(|error| panic!("hashing {}: {error}", path.display()))
                });
                let twice = tree.insert(
                    name.clone(),
                    Kept {
                        attrs: info.attrs.only(Attrs::KEPT_BY_FOLDERS),
                        times: info.times,
                        print,
                    },
                );
                assert!(twice.is_none(), "two entries are {name}");
                if info.is_dir() {
                    walk(fs, &path, &format!("{name}/"), tree);
                }
            }
        }
        let mut tree = BTreeMap::new();
        walk(fs, Path::new(root), "", &mut tree);
        tree
    }

    fn norm(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    /// What the probe run learned, and everything the sweep assertions
    /// compare against: the call count, the fingerprints of what must
    /// survive, and the destination's before/after shape.
    struct Probe {
        total_calls: usize,
        source_prints: Vec<(PathBuf, ContentFingerprint)>,
        sentinel_print: ContentFingerprint,
        dest_before: Vec<String>,
        dest_after: Vec<String>,
        /// The whole finished destination, attributes and dates included.
        dest_tree: BTreeMap<String, Kept>,
        remove_via_calls: Vec<usize>,
    }

    /// One clean run through the wrapper: fixes the total call count the
    /// sweep probes past (+2, like mdfile-core's sweeps) and captures every
    /// expectation the per-n assertions use.
    fn probe_scenario<F: Fs>(scenario: &Scenario, build: &mut dyn FnMut() -> F) -> Probe {
        let mut fs = build();
        let source_prints = scenario
            .watch_sources
            .iter()
            .map(|p| {
                let path = PathBuf::from(p);
                let print = fingerprint_of(&mut fs, &path)
                    .unwrap_or_else(|| panic!("{}: the fixture lost {p}", scenario.name));
                (path, print)
            })
            .collect();
        let sentinel_print = fingerprint_of(&mut fs, Path::new(&scenario.sentinel))
            .unwrap_or_else(|| panic!("{}: the fixture lost the sentinel", scenario.name));
        let dest_before = child_names(&mut fs, &scenario.dest_dir);

        let mut fault = FaultFs::new(&mut fs);
        let clean = run_on(&mut fault, scenario);
        let outcome = clean.unwrap_or_else(|error| {
            panic!(
                "{}: the clean run must succeed, got {error:?}",
                scenario.name
            )
        });
        assert!(
            outcome.completed || !outcome.skipped.is_empty() || !outcome.backups.is_empty(),
            "{}: the clean run must do all but what was skipped",
            scenario.name
        );
        let replaced = usize::from(scenario.taken == ConflictChoice::Replace);
        assert_eq!(
            (outcome.replaced, outcome.backups.len()),
            (replaced, replaced),
            "{}: {outcome:?}",
            scenario.name
        );
        let total_calls = fault.calls();
        let remove_via_calls = fault.remove_via_calls().to_vec();
        // The borrow ends here; the inner fs is read below.

        let dest_after = child_names(&mut fs, &scenario.dest_dir);
        for path in &scenario.expected_dest {
            assert!(
                fingerprint_of(&mut fs, Path::new(path)).is_some(),
                "{}: the clean run did not place {path}",
                scenario.name
            );
        }
        let dest_tree = tree_of(&mut fs, &scenario.dest_dir);
        Probe {
            total_calls,
            source_prints,
            sentinel_print,
            dest_before,
            dest_after,
            dest_tree,
            remove_via_calls,
        }
    }

    // ---- the shared invariant assertions (trait reads only) ----

    /// The planned steps under the names a keep-both decision gave them, and with what
    /// replaced a file under that file's name.
    fn with_actual_names(mut steps: Vec<Step>, records: &[JournalEntry]) -> Vec<Step> {
        for entry in records {
            // A lost `Renamed` line changes nothing about where the file is; the line before
            // the rename names it too.
            if let Record::Renamed { step, from, to } | Record::Moving { step, from, to } =
                &entry.record
                && let Some(Step::Replace {
                    temporary: Some(temporary),
                    ..
                }) = steps.get(*step).cloned()
                && temporary == Path::new(from)
                && let Some(Step::CopyFile { destination, .. }) = steps.get_mut(*step - 1)
            {
                *destination = PathBuf::from(to);
            }
            if let Record::Retargeted { step, from, to } = &entry.record {
                retarget_from(steps.iter_mut().skip(*step), Path::new(from), Path::new(to));
            }
        }
        steps
    }

    /// No watched source changed in place, and none is gone unless the
    /// journal proves the move: a durable `Copied` line matching the bytes at
    /// the planned destination, a `DeleteIntent` naming the source, and (when
    /// present) the deletion after its permission. A rename keeps the bytes at
    /// the planned name and leaves a `Renamed` line, unless the journal died
    /// first. Ported from mdfile-core's `assert_move_sources_accounted`.
    fn assert_sources_accounted(
        fs: &mut dyn Fs,
        sources: &[(PathBuf, ContentFingerprint)],
        journal_path: &Path,
        journal_failed: bool,
        context: &str,
    ) {
        let records = records_of(fs, journal_path);
        let plan_steps: Vec<Step> = records
            .iter()
            .find_map(|entry| match &entry.record {
                Record::Plan { steps } => Some(steps.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let plan_steps = with_actual_names(plan_steps, &records);
        for (path, was) in sources {
            let norm_path = norm(path);
            match fingerprint_of(fs, path) {
                Some(now) => assert_eq!(&now, was, "{context}: {norm_path} changed in place"),
                None => {
                    let renamed = plan_steps.iter().find_map(|step| match step {
                        Step::Rename { from, to, .. }
                        | Step::Replace {
                            source: from,
                            destination: to,
                            temporary: None,
                            ..
                        } => path.strip_prefix(from).ok().map(|rest| {
                            (
                                norm(from),
                                if rest.as_os_str().is_empty() {
                                    to.clone()
                                } else {
                                    to.join(rest)
                                },
                            )
                        }),
                        _ => None,
                    });
                    if let Some((from, now)) = renamed {
                        assert_eq!(
                            fingerprint_of(fs, &now).as_ref(),
                            Some(was),
                            "{context}: {norm_path} was renamed away but is not at {}",
                            now.display()
                        );
                        assert!(
                            journal_failed
                                || records.iter().any(|entry| matches!(&entry.record,
                                    Record::Renamed { from: recorded, .. }
                                        if norm(Path::new(recorded)) == from)),
                            "{context}: {norm_path} left without a journalled rename"
                        );
                        continue;
                    }
                    let (step, dest) = plan_steps
                        .iter()
                        .enumerate()
                        .find_map(|(index, step)| match step {
                            Step::CopyFile {
                                source,
                                destination,
                                ..
                            } if norm(source) == norm_path => Some((index, destination.clone())),
                            _ => None,
                        })
                        .unwrap_or_else(|| {
                            panic!("{context}: {norm_path} vanished with no planned copy step")
                        });
                    let copied = records
                        .iter()
                        .find_map(|entry| match &entry.record {
                            Record::Copied { step: s, fingerprint, .. } if *s == step => {
                                Some(fingerprint.clone())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| {
                            panic!("{context}: {norm_path} is gone but no completion line for its copy survived")
                        });
                    let actual = fingerprint_of(fs, &dest).unwrap_or_else(|| {
                        panic!("{context}: the verified copy {} is gone", dest.display())
                    });
                    assert_eq!(
                        ContentFingerprint(copied),
                        actual,
                        "{context}: {norm_path}'s copy does not match what was verified before its deletion"
                    );
                    let intent = records.iter().position(|entry| {
                        matches!(&entry.record,
                            Record::DeleteIntent { source, .. } if norm(Path::new(source)) == norm_path)
                    });
                    assert!(
                        intent.is_some(),
                        "{context}: {norm_path} was deleted without a journalled DeleteIntent"
                    );
                    let deleted = records.iter().position(|entry| {
                        matches!(&entry.record, Record::SourceDeleted { step: s }
                            if plan_steps.get(*s).is_some_and(|planned| matches!(planned,
                                Step::DeleteSource { source, .. } if norm(source) == norm_path)))
                    });
                    if let Some(deleted) = deleted {
                        assert!(
                            deleted > intent.expect("checked above"),
                            "{context}: {norm_path}'s deletion was journalled before its permission"
                        );
                    }
                }
            }
        }
    }

    /// After a crash, nothing journalled complete may have lost its bytes:
    /// every durable `Copied` line matches the content at its destination.
    /// Ported from mdfile-core's `assert_crash_complete_copies_sound`.
    fn assert_journalled_copies_match_disk(fs: &mut dyn Fs, journal_path: &Path, context: &str) {
        let records = records_of(fs, journal_path);
        let Some(plan_steps) = records.iter().find_map(|entry| match &entry.record {
            Record::Plan { steps } => Some(steps.clone()),
            _ => None,
        }) else {
            assert!(
                !records
                    .iter()
                    .any(|entry| matches!(&entry.record, Record::Copied { .. })),
                "{context}: a copy was journalled complete without a plan record"
            );
            return;
        };
        for entry in &records {
            if let Record::Copied {
                step, fingerprint, ..
            } = &entry.record
            {
                let Step::CopyFile { destination, .. } = &plan_steps[*step] else {
                    panic!("{context}: the journal copied step {step}, which is not a copy");
                };
                let actual = fingerprint_of(fs, destination).unwrap_or_else(|| {
                    panic!(
                        "{context}: the journalled copy {} lost its content in the crash",
                        destination.display()
                    )
                });
                assert_eq!(
                    ContentFingerprint(fingerprint.clone()),
                    actual,
                    "{context}: {} collapsed in the crash but is still journalled complete",
                    destination.display()
                );
            }
        }
    }

    /// The outcome arms, classified exactly like mdfile-core's `fail_sweep`:
    /// sources accounted on every arm; the sentinel never moves; a completed
    /// run's destination is the finished tree and its journal ends
    /// `Done:completed`; a stopped run reports its uncertain leftovers;
    /// a journal failure outside the steps leaves the before or after tree;
    /// a planning failure leaves no journal and nothing written.
    fn classify_and_assert(
        fs: &mut dyn Fs,
        scenario: &Scenario,
        probe: &Probe,
        context: &str,
        result: &Result<Outcome, RunError>,
    ) {
        let journal_path = Path::new(&scenario.journal_path);
        let records = records_of(fs, journal_path);
        if !records.is_empty() {
            assert!(
                matches!(&records[0].record, Record::Header { kind } if *kind == scenario.kind),
                "{context}: the journal opens with the wrong header"
            );
        }
        if scenario.taken == ConflictChoice::Replace {
            // It may have made way, and then there is one of it beside its old place.
            let at: Vec<String> = child_names(fs, &scenario.dest_dir)
                .into_iter()
                .filter(|child| {
                    let path = Path::new(&scenario.dest_dir).join(child);
                    fingerprint_of(fs, &path) == Some(probe.sentinel_print.clone())
                })
                .collect();
            assert!(
                matches!(&at[..], [name] if name == "sentinel.txt" || name.contains("(replaced ")),
                "{context}: the replaced file is at {at:?}"
            );
        } else {
            assert_eq!(
                fingerprint_of(fs, Path::new(&scenario.sentinel)),
                Some(probe.sentinel_print.clone()),
                "{context}: the destination sentinel changed"
            );
        }
        // Reported as uncertain or as the entry the journal failed on, or journalled
        // under a name in between: a case-only rename that stops halfway leaves the
        // file at its intermediate name.
        let reported = |outcome: &Outcome, child: &str| {
            let named = |path: &Path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy() == child)
            };
            outcome.uncertain.iter().any(|path| named(path))
                || outcome.backups.iter().any(|backup| named(&backup.path))
                || outcome
                    .failed
                    .iter()
                    .any(|failed| failed.reason.starts_with("journal:") && named(&failed.path))
                || records.iter().any(|entry| {
                    matches!(&entry.record, Record::Renamed { to, .. } if named(Path::new(to)))
                })
        };
        match result {
            Ok(outcome) => {
                let journal_failed = outcome
                    .failed
                    .iter()
                    .any(|failed| failed.reason.starts_with("journal:"));
                assert_sources_accounted(
                    fs,
                    &probe.source_prints,
                    journal_path,
                    journal_failed,
                    context,
                );
                let children = child_names(fs, &scenario.dest_dir);
                let all_but_the_bin = scenario.taken == ConflictChoice::Replace
                    && outcome.replaced == 1
                    && outcome.failed.is_empty()
                    && outcome.uncertain.is_empty()
                    && outcome.sources_left.is_empty();
                if all_but_the_bin {
                    assert_eq!(
                        tree_of(fs, &scenario.dest_dir),
                        probe.dest_tree,
                        "{context}: something about the result differs"
                    );
                }
                if outcome.completed {
                    assert_eq!(
                        children, probe.dest_after,
                        "{context}: completed, but the destination is not the finished tree"
                    );
                    assert_eq!(
                        tree_of(fs, &scenario.dest_dir),
                        probe.dest_tree,
                        "{context}: completed, but something about the result differs"
                    );
                    assert!(
                        matches!(
                            &records
                                .last()
                                .expect("a completed run leaves records")
                                .record,
                            Record::Done { completed: true }
                        ),
                        "{context}: completed but the journal does not end Done:completed"
                    );
                } else {
                    // A fault landed mid-run and one item failed: nothing
                    // beyond the journal's records (and the reported
                    // uncertain real-name files) sits in the destination.
                    for child in &children {
                        assert!(
                            probe.dest_before.contains(child)
                                || probe.dest_after.contains(child)
                                || reported(outcome, child),
                            "{context}: {child} sits in the destination undocumented"
                        );
                    }
                }
            }
            Err(RunError::Stopped(partial)) => {
                assert!(
                    !partial.completed,
                    "{context}: a stopped run is never completed"
                );
                assert_sources_accounted(fs, &probe.source_prints, journal_path, true, context);
                for child in child_names(fs, &scenario.dest_dir) {
                    assert!(
                        probe.dest_before.contains(&child)
                            || probe.dest_after.contains(&child)
                            || reported(partial, &child),
                        "{context}: {child} sits in the destination undocumented"
                    );
                }
            }
            Err(RunError::Journal(_)) => {
                // Outside the step loop (journal creation): nothing ran —
                // the tree is the before or the after one, nothing between.
                let children = child_names(fs, &scenario.dest_dir);
                assert!(
                    children == probe.dest_before || children == probe.dest_after,
                    "{context}: a journal failure outside the steps must leave the\nbefore or after tree, got {children:?}"
                );
                assert_sources_accounted(fs, &probe.source_prints, journal_path, true, context);
            }
            Err(RunError::Plan(_)) => {
                // The fault landed in planning: nothing was written and no
                // journal exists.
                assert_eq!(
                    child_names(fs, &scenario.dest_dir),
                    probe.dest_before,
                    "{context}: a planning failure must leave the destination untouched"
                );
                assert_sources_accounted(fs, &probe.source_prints, journal_path, true, context);
                assert!(
                    records.is_empty(),
                    "{context}: a planning failure must not leave a journal"
                );
            }
            Err(other) => panic!("{context}: unexpected run error {other:?}"),
        }
    }

    /// Undo after any prefix brings both trees back, dates and attributes included.
    /// Exempt are the files the run reported as uncertain, and the folders kept
    /// because one is in them.
    fn assert_undo_restores(
        fs: &mut dyn Fs,
        scenario: &Scenario,
        before: &(BTreeMap<String, Kept>, BTreeMap<String, Kept>),
        outcome: &Outcome,
        context: &str,
    ) {
        let done = undo(
            fs,
            Path::new(&scenario.journal_path),
            Path::new(&scenario.undo_journal_path),
            Instant::now(),
        );
        let kept = match done {
            Ok(undone) => undone.kept,
            Err(UndoError::NothingToUndo(_)) => Vec::new(),
            Err(error) => panic!("{context}: undo failed: {error}"),
        };
        let root = format!("{}/", norm(Path::new(&scenario.dest_dir)));
        let uncertain: Vec<String> = outcome
            .uncertain
            .iter()
            .filter_map(|path| norm(path).strip_prefix(&root).map(str::to_string))
            .collect();
        let certain = |mut tree: BTreeMap<String, Kept>| {
            tree.retain(|path, _| {
                !uncertain
                    .iter()
                    .any(|file| file == path || file.starts_with(&format!("{path}/")))
            });
            tree
        };
        let dates_aside = |mut tree: BTreeMap<String, Kept>| {
            for folder in scenario.worked_in {
                if let Some(kept) = tree.get_mut(*folder) {
                    kept.times.modified = 0;
                }
            }
            tree
        };
        assert_eq!(
            dates_aside(tree_of(fs, &scenario.source_dir)),
            dates_aside(before.0.clone()),
            "{context}: the source did not come back; kept={kept:?}"
        );
        assert_eq!(
            certain(tree_of(fs, &scenario.dest_dir)),
            certain(before.1.clone()),
            "{context}: the destination did not come back; kept={kept:?}"
        );
    }

    // ---- THE SHARED SWEEP DRIVER ----

    /// Acceptance gate 1, implementation-agnostic: one clean run fixes the
    /// call count and the finished shape; then, for every n of
    /// `1..=total + 2`, a fresh fixture is built, [`FaultFs::fail_at`] arms
    /// the n-th call, the SAME engine request runs, the invariant assertions
    /// classify the outcome, and undo runs over whatever is left: the shape of
    /// mdfile-core's `fail_sweep`. Nothing here knows which implementation sits
    /// underneath.
    fn sweep_fail_every_call<F: Fs>(scenario: &Scenario, build: &mut dyn FnMut() -> F) {
        let probe = probe_scenario(scenario, build);
        for n in 1..=probe.total_calls + 2 {
            let context = format!("{} n={n}", scenario.name);
            let mut fs = build();
            let before = (
                tree_of(&mut fs, &scenario.source_dir),
                tree_of(&mut fs, &scenario.dest_dir),
            );
            let mut fault = FaultFs::new(&mut fs);
            fault.fail_at(n);
            let result = run_on(&mut fault, scenario);
            fault.disarm();
            // The borrow ends here; the inner fs is read below.
            classify_and_assert(&mut fs, scenario, &probe, &context, &result);
            match &result {
                Ok(outcome) => {
                    assert_undo_restores(&mut fs, scenario, &before, outcome, &context);
                }
                Err(RunError::Stopped(_)) => {
                    // The journal died mid-run, so its prefix may not name everything
                    // that happened. Undo still says why it keeps what it keeps.
                    if let Ok(undone) = undo(
                        &mut fs,
                        Path::new(&scenario.journal_path),
                        Path::new(&scenario.undo_journal_path),
                        Instant::now(),
                    ) {
                        for kept in &undone.kept {
                            assert!(
                                matches!(kept,
                                    ItemOutcome::Kept { reason, .. } if !reason.is_empty()),
                                "{context}: undo kept an item without saying why: {kept:?}"
                            );
                        }
                    }
                }
                Err(_) => {}
            }
        }
    }

    // ---- the proven scenarios ----

    #[test]
    fn sweep_one_volume_on_the_fake() {
        for scenario in same_volume_scenarios(&Roots::fake("C:/dst")) {
            sweep_fail_every_call(&scenario, &mut fake_copy_fixture);
        }
    }

    #[test]
    fn sweep_moves_between_volumes_on_the_fake() {
        let roots = Roots::fake("D:/dst");
        for scenario in between_volumes(&roots) {
            sweep_fail_every_call(&scenario, &mut fake_move_cross_fixture);
        }
    }

    /// A volume like a FAT stick: no identities to go by, no streams, dates that are rounded.
    fn fake_stick_fixture() -> FakeFs {
        let mut fake = fake_copy_fixture();
        fake.mount("N:", FAT32, 1_000_000_000);
        fake.create_dir("N:/dst");
        fake.write_file("N:/dst/sentinel.txt", b"keep me".to_vec());
        fake
    }

    #[test]
    fn sweep_replacing_without_identities_on_the_fake() {
        let scenario = one_replaced_on_fat(&Roots::fake("N:/dst"));
        sweep_fail_every_call(&scenario, &mut fake_stick_fixture);
        ordinals_match(&scenario, fake_stick_fixture);
    }

    /// The stand-in for a second volume behaves like one.
    #[test]
    fn sweep_moves_between_volumes_on_one_volume_of_the_fake() {
        let roots = Roots::fake("C:/dst");
        for scenario in between_volumes(&roots) {
            let probe = probe_scenario(&scenario, &mut || {
                SplitVolume::new(fake_copy_fixture(), &roots.dst)
            });
            assert!(
                !probe.remove_via_calls.is_empty(),
                "{}: the move must copy and delete, not rename",
                scenario.name
            );
            sweep_fail_every_call(&scenario, &mut || {
                SplitVolume::new(fake_copy_fixture(), &roots.dst)
            });
        }
    }

    // ---- the ordinal equivalence proof ----

    /// The proof the suite stands on: `fail_at(n)` on the WRAPPER and
    /// `fail_at(n)` on the bare fake fire the SAME ordinal — same results,
    /// same final counters — for every n of the sweep range, and the
    /// wrapper's injected call is counted but never delegated. The wrapper's
    /// numbering IS the fake's.
    #[test]
    fn fault_at_n_matches_the_fake_fail_at_n() {
        for scenario in same_volume_scenarios(&Roots::fake("C:/dst")) {
            ordinals_match(&scenario, fake_copy_fixture);
        }
        let apart = Roots::fake("D:/dst");
        for scenario in between_volumes(&apart) {
            ordinals_match(&scenario, fake_move_cross_fixture);
        }
    }

    fn ordinals_match(scenario: &Scenario, mut fixture: fn() -> FakeFs) {
        let probe = probe_scenario(scenario, &mut fixture);
        for n in 1..=probe.total_calls + 2 {
            let context = format!("{} equivalence n={n}", scenario.name);
            // Leg A: the fake's own arm.
            let mut fake = fixture();
            fake.fail_at(n);
            let with_fake = run_on(&mut fake, scenario);
            fake.disarm();
            // Leg B: the wrapper's arm over an unarmed fake.
            let mut inner = fixture();
            let mut fault = FaultFs::new(&mut inner);
            fault.fail_at(n);
            let with_wrapper = run_on(&mut fault, scenario);
            fault.disarm();
            let wrapper_calls = fault.calls();
            // The borrow ends here; the inner fs is read below.
            assert_eq!(
                with_fake, with_wrapper,
                "{context}: the wrapper's fail_at must fire at the same ordinal as the fake's"
            );
            assert_eq!(
                fake.calls(),
                wrapper_calls,
                "{context}: the wrapper counts exactly what the fake counts"
            );
            let fired = n <= probe.total_calls;
            assert_eq!(
                inner.calls(),
                wrapper_calls - usize::from(fired),
                "{context}: the injected call is counted but not delegated"
            );
            if !fired && with_wrapper.is_ok() {
                // The run finished clean: no hold may linger (the leg's own
                // introspection — the driver cannot see holds generically).
                assert_eq!(inner.holds_active(), 0, "{context}: a hold lingered");
            }
        }
    }

    // ---- the crash legs (fake-only; a real kill is task 9's child) ----

    /// The crash sweep over the cross-volume move, through the WRAPPER's
    /// crash model: call n executes, everything after it is refused, and the
    /// inner is exactly the world at call n. The test then applies the
    /// fake's own crash as the power-loss stand-in and asserts the fresh
    /// process's view: sources accounted by the durable journal, no journalled
    /// copy whose bytes collapsed, no hold left. Outcomes are not asserted —
    /// the dead process's engine keeps failing, not running (module
    /// documentation).
    #[test]
    fn crash_sweep_move_cross_volume_through_the_wrapper() {
        let name = "crash_move_cross_volume";
        let scenario = move_file(&Roots::fake("D:/dst"));
        let probe = probe_scenario(&scenario, &mut fake_move_cross_fixture);
        for n in 1..=probe.total_calls + 2 {
            let context = format!("{name} n={n}");
            let mut fake = fake_move_cross_fixture();
            let mut fault = FaultFs::new(&mut fake);
            fault.crash_at(n);
            let _outcome = run_on(&mut fault, &scenario);
            fault.disarm();
            // The borrow ends here; the inner fs is read below.
            // The inner saw exactly the calls up to the crash — no call past
            // n reached it, so it IS the fresh process's world.
            assert_eq!(
                fake.calls(),
                n.min(probe.total_calls),
                "{context}: the inner must have seen exactly the calls up to the crash"
            );
            // The power goes: the fake's own crash model applies, and a fresh
            // process reads what is left.
            fake.crash();
            fake.disarm();
            assert_eq!(
                fake.holds_active(),
                0,
                "{context}: the crash released every hold"
            );
            assert_sources_accounted(
                &mut fake,
                &probe.source_prints,
                Path::new(&scenario.journal_path),
                true,
                &context,
            );
            assert_journalled_copies_match_disk(
                &mut fake,
                Path::new(&scenario.journal_path),
                &context,
            );
        }
    }

    /// The wrapper's crash composes with the fake's torn-tail leg: crash at
    /// the last call, tear the tail, and the raw lines differ from the
    /// intact read exactly by the truncated last line, which `read_journal`'s
    /// checksum parse then drops.
    #[test]
    fn crash_and_torn_tail_compose_through_the_wrapper() {
        let scenario = move_file(&Roots::fake("D:/dst"));
        let probe = probe_scenario(&scenario, &mut fake_move_cross_fixture);
        let mut fake = fake_move_cross_fixture();
        let mut fault = FaultFs::new(&mut fake);
        fault.crash_at(probe.total_calls);
        let _outcome = run_on(&mut fault, &scenario);
        fault.disarm();
        // The borrow ends here; the inner fs is read below.
        fake.crash();
        fake.disarm(); // the fresh process reads what is left
        let journal = Path::new(&scenario.journal_path);
        let full = fake.journal_read(journal).expect("the full journal reads");
        let full_records = read_journal(&mut fake, journal).expect("the full journal parses");
        fake.crash_torn_journal();
        let torn = fake.journal_read(journal).expect("the torn journal reads");
        let torn_records = read_journal(&mut fake, journal).expect("the torn journal parses");
        assert_eq!(
            torn.len(),
            full.len(),
            "the tear truncates the last line in place"
        );
        let (t, f) = (
            torn.last().expect("the move leaves journal lines"),
            full.last().expect("the move leaves journal lines"),
        );
        assert!(
            f.starts_with(t.as_slice()) && t.len() < f.len(),
            "the last line must be a genuinely torn prefix of the intact one"
        );
        assert_eq!(
            torn_records.len() + 1,
            full_records.len(),
            "the torn tail's record is dropped by the checksum parse"
        );
    }

    // ---- wrapper unit tests: counting and arm ordering ----

    /// The wrapper counts every trait call the fake counts, in the same
    /// order — twelve counted calls here, `release_hold` the uncounted
    /// thirteenth — with the journal calls through the same counter.
    #[test]
    fn counting_matches_the_fake_call_for_call() {
        let seed = |fake: &mut FakeFs| {
            fake.mount("C:", NTFS, 1_000_000);
            fake.write_file("C:/a.txt", b"x".to_vec());
        };
        let mut bare = FakeFs::new();
        seed(&mut bare);
        let mut inner = FakeFs::new();
        seed(&mut inner);
        let mut fault = FaultFs::new(&mut inner);

        let step = |fs: &mut dyn Fs| {
            let p = Path::new("C:/a.txt");
            let _ = fs.stat(p);
            let _ = fs.create_dir(Path::new("C:/d"));
            let _ = fs.read_dir(Path::new("C:/"));
            let _ = fs.volume(p);
            let _ = fs.fingerprint(p);
            let _ = fs.flush(p);
            if let Ok(hold) = fs.hold(p) {
                fs.release_hold(hold);
            }
            let _ = fs.set_dir_info(Path::new("C:/d"), Times::default(), Attrs::default());
            let journal = Path::new("J:/ops/1.journal");
            let _ = fs.journal_open(journal);
            let _ = fs.journal_append(journal, b"line");
            let _ = fs.journal_flush(journal);
            let _ = fs.journal_read(journal);
        };
        step(&mut bare);
        step(&mut fault);
        assert_eq!(
            fault.calls(),
            bare.calls(),
            "the wrapper counts exactly what the fake counts"
        );
        assert_eq!(
            fault.calls(),
            12,
            "twelve counted calls; release_hold is the thirteenth and uncounted"
        );
        assert_eq!(inner.calls(), 12, "every counted call was delegated");

        // Ordinal equivalence on the unit level: the same n-th call fails on
        // both, with the same message; the wrapper counts the injected call
        // and does not delegate it; the arm is one-shot.
        for n in 1..=bare.calls() + 1 {
            let mut a = FakeFs::new();
            seed(&mut a);
            a.fail_at(n);
            let mut b = FakeFs::new();
            seed(&mut b);
            let mut fault = FaultFs::new(&mut b);
            fault.fail_at(n);
            for k in 1..=n + 1 {
                let from_fake = a.stat(Path::new("C:/a.txt"));
                let from_wrapper = fault.stat(Path::new("C:/a.txt"));
                if k == n {
                    let error = from_wrapper.expect_err("the injected call fails");
                    assert_eq!(
                        error.to_string(),
                        format!("injected failure at call {n}"),
                        "n={n}: the wrapper's message must be the fake's, verbatim"
                    );
                    assert_eq!(
                        from_fake
                            .expect_err("the fake's own arm fires too")
                            .to_string(),
                        error.to_string(),
                        "n={n}: same message from the fake's own arm"
                    );
                } else {
                    assert!(
                        from_fake.is_ok() && from_wrapper.is_ok(),
                        "n={n} k={k}: only call n fails"
                    );
                }
            }
            assert_eq!(a.calls(), n + 1, "n={n}: the fake counts the failed call");
            assert_eq!(
                fault.calls(),
                n + 1,
                "n={n}: the wrapper counts the failed call too — same numbering"
            );
            assert_eq!(
                b.calls(),
                n,
                "n={n}: the injected call was counted but not delegated"
            );
        }
    }

    /// The injected failure does not execute the call: the inner never sees
    /// it and nothing it would have done happens.
    #[test]
    fn the_injected_failure_does_not_execute_the_call() {
        let mut inner = FakeFs::new();
        inner.mount("C:", NTFS, 1_000_000);
        let mut fault = FaultFs::new(&mut inner);
        fault.fail_at(1);
        let error = fault
            .create_dir(Path::new("C:/new"))
            .expect_err("call 1 is injected");
        assert_eq!(error.to_string(), "injected failure at call 1");
        // The borrow ends here; the inner fs is read below.
        assert_eq!(
            inner.calls(),
            0,
            "the injected call never reached the inner"
        );
        assert!(
            inner.stat(Path::new("C:/new")).is_err(),
            "nothing was created"
        );
    }

    /// The crashed wrapper refuses every later call with the crash message,
    /// refuses `release_hold` with them, is not counted for refusals, and
    /// disarm does not revive it. The inner is read only after the wrapper
    /// is dropped (the wrapper holds the only borrow) — which is exactly the
    /// fresh-process observation order anyway.
    #[test]
    fn the_crashed_wrapper_refuses_every_later_call() {
        let mut inner = FakeFs::new();
        inner.mount("C:", NTFS, 1_000_000);
        inner.write_file("C:/a.txt", b"x".to_vec());
        let mut fault = FaultFs::new(&mut inner);
        let hold = fault.hold(Path::new("C:/a.txt")).expect("call 1 holds");
        fault.crash_at(2);
        fault
            .journal_open(Path::new("J:/ops/1.journal"))
            .expect("call 2 executes, then the crash fires");
        assert_eq!(fault.crashed(), Some(2));
        let error = fault
            .stat(Path::new("C:/a.txt"))
            .expect_err("call 3 is refused");
        assert_eq!(error.to_string(), "the process crashed at call 2");
        assert_eq!(fault.calls(), 2, "refused calls are not counted");
        fault.release_hold(hold);
        fault.disarm();
        assert!(
            fault.stat(Path::new("C:/a.txt")).is_err(),
            "disarm clears arms, not the crash"
        );
        // The borrow ends here; the inner fs is read below.
        // The fresh-process stand-in observes the inner now.
        assert_eq!(
            inner.calls(),
            2,
            "no call past the crash — not even the release — reached the inner"
        );
        assert_eq!(
            inner.holds_active(),
            1,
            "a dead process makes no calls: the release was refused too"
        );
        // The inner's crash model clears the holds the process died holding.
        inner.crash();
        assert_eq!(inner.holds_active(), 0, "holds die with the process");
    }

    /// Arming replaces the arm; the arm is one-shot; `disarm` takes a
    /// not-yet-fired arm back.
    #[test]
    fn arming_replaces_and_disarm_clears_the_arm() {
        let mut inner = FakeFs::new();
        inner.mount("C:", NTFS, 1_000_000);
        inner.write_file("C:/a.txt", b"x".to_vec());
        let mut fault = FaultFs::new(&mut inner);
        fault.fail_at(4);
        fault.fail_at(2); // arming replaces
        assert!(fault.stat(Path::new("C:/a.txt")).is_ok(), "call 1 passes");
        assert_eq!(
            fault
                .stat(Path::new("C:/a.txt"))
                .expect_err("call 2")
                .to_string(),
            "injected failure at call 2",
            "the later arming won"
        );
        assert!(
            fault.stat(Path::new("C:/a.txt")).is_ok(),
            "call 3 passes: the arm is one-shot"
        );
        fault.fail_at(4);
        fault.disarm();
        assert!(
            fault.stat(Path::new("C:/a.txt")).is_ok(),
            "call 4 passes after disarming"
        );
        assert_eq!(fault.calls(), 4);
        assert_eq!(
            inner.calls(),
            3,
            "calls 1, 3 and 4 reached the inner; the injected call 2 never did"
        );
    }

    /// The world changes once the armed call has run, and not before.
    #[test]
    fn after_call_runs_once_the_call_has() {
        let mut inner = FakeFs::new();
        inner.mount("C:", NTFS, 1_000_000);
        let changed = std::cell::Cell::new(0);
        let mut change = || changed.set(changed.get() + 1);
        let mut fault = FaultFs::new(&mut inner);
        fault.after_call(2, &mut change);
        let _ = fault.stat(Path::new("C:/"));
        assert_eq!(changed.get(), 0);
        fault.fail_at(2);
        assert!(fault.stat(Path::new("C:/")).is_err());
        assert_eq!(changed.get(), 1, "whatever the call answered");
        let _ = fault.stat(Path::new("C:/"));
        assert_eq!(changed.get(), 1, "once");
    }

    // ---- the real adapter (PLAN §9 task 3) ----
    //
    // The SAME driver, scenarios and assertions, with `WinFs` underneath. Each
    // fixture resets a temp tree with std and hands the driver a fresh adapter.
    // Crash legs stay fake-only: a real process kill is task 9's spawned child.
    // Nothing outside the fixture folders is touched.
    #[cfg(windows)]
    mod real {
        use super::*;
        use crate::ops::WinFs;
        use crate::ops::testing::{Root, junction, seed_source_tree, settle, wide};
        use mdfile_core::ops::{Refusal, Reparse};
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, GetDriveTypeW,
        };

        /// Names a folder on a second volume, such as a mounted VHD, for the moves
        /// between volumes.
        const SECOND_VOLUME: &str = "MDFILE_TEST_SECOND_VOLUME";
        /// Names a folder on a FAT32 or exFAT volume.
        const FAT_VOLUME: &str = "MDFILE_TEST_FAT_VOLUME";
        /// `GetDriveTypeW`'s answer for a local fixed drive.
        const FIXED_DRIVE: u32 = 3;

        fn string_of(path: &Path) -> String {
            path.to_string_lossy().into_owned()
        }

        /// The source under one root, the destination and the journals under another.
        struct Disk {
            source: PathBuf,
            destination: PathBuf,
        }

        impl Disk {
            fn roots(&self) -> Roots {
                let ops = self.destination.join("ops");
                Roots {
                    src: string_of(&self.source.join("src")),
                    dst: string_of(&self.destination.join("dst")),
                    journal: string_of(&ops.join("1.journal")),
                    undo_journal: string_of(&ops.join("2.journal")),
                }
            }

            fn build(&self) -> WinFs {
                let dst = self.destination.join("dst");
                for root in [&self.source, &self.destination] {
                    if root.exists() {
                        std::fs::remove_dir_all(root)
                            .unwrap_or_else(|e| panic!("clearing {}: {e}", root.display()));
                    }
                }
                seed_source_tree(&self.source.join("src"));
                std::fs::create_dir_all(&dst).expect("seed the destination");
                std::fs::create_dir_all(self.destination.join("ops")).expect("seed the journals");
                std::fs::write(dst.join("sentinel.txt"), b"keep me").expect("seed the sentinel");
                settle(&dst.join("sentinel.txt"), 1_600_700_000, 0);
                WinFs::new()
            }

            fn sweep_moves_between_volumes(&self) {
                let roots = self.roots();
                for scenario in between_volumes(&roots) {
                    let probe = probe_scenario(&scenario, &mut || self.build());
                    assert!(!probe.remove_via_calls.is_empty(), "{}", scenario.name);
                    sweep_fail_every_call(&scenario, &mut || self.build());
                }
            }
        }

        fn one_volume(root: &Root) -> Disk {
            Disk {
                source: root.path.join("a"),
                destination: root.path.join("b"),
            }
        }

        fn sweep(scenario: fn(&Roots) -> Scenario, tag: &str) {
            let root = Root::temp(tag);
            let disk = one_volume(&root);
            sweep_fail_every_call(&scenario(&disk.roots()), &mut || disk.build());
        }

        #[test]
        fn sweep_copy_file_on_the_disk() {
            sweep(copy_file, "copy_file");
        }

        #[test]
        fn sweep_copy_folder_on_the_disk() {
            sweep(copy_folder, "copy_folder");
        }

        #[test]
        fn sweep_move_file_on_the_disk() {
            sweep(move_file, "move_file");
        }

        #[test]
        fn sweep_move_folder_on_the_disk() {
            sweep(move_folder, "move_folder");
        }

        #[test]
        fn sweep_taken_names_on_the_disk() {
            sweep(|roots| one_skipped(roots, OpKind::Copy), "copy_skip");
            sweep(|roots| one_skipped(roots, OpKind::Move), "move_skip");
            sweep(|roots| same_names(roots, OpKind::Copy), "copy_twins");
        }

        #[test]
        fn sweep_replacing_on_the_disk() {
            sweep(|roots| one_replaced(roots, OpKind::Copy), "copy_replace");
            sweep(|roots| one_replaced(roots, OpKind::Move), "move_replace");
        }

        #[test]
        fn sweep_replacing_between_stand_in_volumes_on_the_disk() {
            sweep_apart(|roots| one_replaced(roots, OpKind::Move), "apart_replace");
        }

        #[test]
        fn sweep_replacing_on_fat() {
            let Some(volume) = std::env::var_os(FAT_VOLUME) else {
                eprintln!("skipping the replacing on FAT: {FAT_VOLUME} is not set");
                return;
            };
            let source = Root::temp("fat_replace_src");
            let destination = Root::new(Path::new(&volume), "fat_replace_dst");
            let disk = Disk {
                source: source.path.join("a"),
                destination: destination.path.join("b"),
            };
            sweep_fail_every_call(&one_replaced_on_fat(&disk.roots()), &mut || disk.build());
        }

        /// The capitals of the old name are its own, a program that has it open keeps it, and
        /// one with a second name keeps its content there.
        #[test]
        fn a_replaced_file_is_the_one_that_was_there() {
            let root = Root::temp("replace_names");
            let (from, to) = (root.path.join("from"), root.path.join("to"));
            for folder in [&from, &to] {
                std::fs::create_dir(folder).expect("a folder");
            }
            std::fs::write(from.join("report.txt"), b"new").expect("the new file");
            let old = to.join("Report.TXT");
            std::fs::write(&old, b"old").expect("the old file");
            settle(
                &old,
                1_600_000_000,
                FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN,
            );
            std::fs::hard_link(&old, root.path.join("second name.txt")).expect("a hard link");
            let mut fs = WinFs::new();
            let identity = fs.stat(&old).expect("the old file").identity;
            let journal = |n: usize| root.path.join(format!("{n}.journal"));
            let replace = |fs: &mut WinFs, n: usize| {
                // Without a bin: a delete there needs the program itself as its helper.
                let volume = identity.expect("this volume has identities").volume;
                let decisions = Decisions {
                    default: Some(ConflictChoice::Replace),
                    untrusted_bins: [volume].into(),
                    ..Decisions::default()
                };
                Engine::new(fs)
                    .execute_request(
                        &Request::Copy {
                            sources: vec![from.join("report.txt")],
                            destination_dir: to.clone(),
                        },
                        &decisions,
                        &journal(n),
                        Instant::now(),
                        &mut RunAll,
                    )
                    .expect("the copy runs")
            };

            let open = std::fs::File::open(&old).expect("another program");
            let held = fs.hold_to_read(&old).expect("one that shares no deletion");
            let outcome = replace(&mut fs, 1);
            assert_eq!(outcome.replaced, 0, "{outcome:?}");
            assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
            assert_eq!(child_names(&mut fs, &string_of(&to)), ["Report.TXT"]);
            fs.release_hold(held);
            drop(open);

            let outcome = replace(&mut fs, 2);
            assert_eq!(outcome.replaced, 1, "{outcome:?}");
            let [backup] = &outcome.backups[..] else {
                panic!("{outcome:?}");
            };
            assert_eq!(
                fs.stat(&backup.path).expect("the backup").identity,
                identity
            );
            let names = child_names(&mut fs, &string_of(&to));
            assert!(names.contains(&"report.txt".to_string()), "{names:?}");
            assert_eq!(std::fs::read(to.join("report.txt")).expect("it"), b"new");
            assert_eq!(
                std::fs::metadata(to.join("report.txt"))
                    .expect("it")
                    .file_attributes()
                    & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN),
                0
            );
            assert_eq!(
                std::fs::read(root.path.join("second name.txt")).expect("the other name"),
                b"old"
            );

            let undone =
                undo(&mut fs, &journal(2), &journal(3), Instant::now()).expect("the undo runs");
            assert!(undone.completed, "{undone:?}");
            assert_eq!(child_names(&mut fs, &string_of(&to)), ["Report.TXT"]);
            assert_eq!(fs.stat(&old).expect("the old file").identity, identity);
            // The folder can go only without it.
            settle(&old, 1_600_000_000, 0);
        }

        #[test]
        fn sweep_taken_names_between_stand_in_volumes_on_the_disk() {
            sweep_apart(|roots| one_skipped(roots, OpKind::Move), "apart_skip");
            sweep_apart(|roots| same_names(roots, OpKind::Move), "apart_twins");
        }

        #[test]
        fn sweep_renames_on_the_disk() {
            sweep(
                |roots| rename(roots, "sweep_rename", "renamed.txt"),
                "rename",
            );
            sweep(
                |roots| rename(roots, "sweep_case_only_rename", "F1.TXT"),
                "case_rename",
            );
        }

        /// The copy, verify and delete path of a move between volumes, on any machine.
        fn sweep_apart(scenario: fn(&Roots) -> Scenario, tag: &str) {
            let root = Root::temp(tag);
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut build = || SplitVolume::new(disk.build(), &roots.dst);
            let scenario = scenario(&roots);
            let probe = probe_scenario(&scenario, &mut build);
            assert!(!probe.remove_via_calls.is_empty(), "{}", scenario.name);
            sweep_fail_every_call(&scenario, &mut build);
        }

        #[test]
        fn sweep_move_file_between_stand_in_volumes_on_the_disk() {
            sweep_apart(move_file, "apart_file");
        }

        #[test]
        fn sweep_move_folder_between_stand_in_volumes_on_the_disk() {
            sweep_apart(move_folder, "apart_folder");
        }

        /// A folder to work in on another fixed volume than `path`'s: the one the
        /// environment names, else the root of the first drive that has one.
        fn second_volume(path: &Path) -> Option<PathBuf> {
            let mut fs = WinFs::new();
            let here = fs.volume(path).expect("the temp volume").id;
            let mut elsewhere = |root: &Path| fs.volume(root).is_ok_and(|volume| volume.id != here);
            if let Some(named) = std::env::var_os(SECOND_VOLUME) {
                let named = PathBuf::from(named);
                assert!(
                    elsewhere(&named),
                    "{SECOND_VOLUME} must name a folder on another volume"
                );
                return Some(named);
            }
            (b'A'..=b'Z')
                .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
                .find(|drive| {
                    // SAFETY: a NUL-terminated drive root.
                    let kind = unsafe { GetDriveTypeW(wide(drive).as_ptr()) };
                    kind == FIXED_DRIVE && elsewhere(drive)
                })
        }

        #[test]
        fn sweep_moves_between_real_volumes() {
            let source = Root::temp("move_src");
            let Some(volume) = second_volume(&source.path) else {
                eprintln!(
                    "skipping the moves between real volumes: no second fixed volume, and {SECOND_VOLUME} is not set"
                );
                return;
            };
            let destination = Root::new(&volume, "move_dst");
            Disk {
                source: source.path.join("a"),
                destination: destination.path.join("b"),
            }
            .sweep_moves_between_volumes();
        }

        /// FAT keeps no alternate streams: a copy says what it leaves behind, a move
        /// of such a file stays where it is.
        #[test]
        fn fat_loses_no_stream_without_saying_so() {
            let Some(volume) = std::env::var_os(FAT_VOLUME) else {
                eprintln!("skipping the FAT copy and move: {FAT_VOLUME} is not set");
                return;
            };
            let source = Root::temp("fat_src");
            let destination = Root::new(Path::new(&volume), "fat_dst");
            let src = source.path.join("src");
            seed_source_tree(&src);
            let mut fs = WinFs::new();
            assert!(
                !fs.volume(&destination.path)
                    .expect("the FAT volume")
                    .caps
                    .named_streams,
                "{FAT_VOLUME} must name a folder on a FAT32 or exFAT volume"
            );
            let before = tree_of(&mut fs, &string_of(&src));
            let journals = Root::temp("fat_ops");

            let copy = Request::Copy {
                sources: vec![src.join("sub")],
                destination_dir: destination.path.clone(),
            };
            let plan = Engine::new(&mut fs).plan(&copy).expect("the copy plans");
            assert!(
                plan.losses
                    .iter()
                    .any(|loss| loss.path == src.join("sub").join("deep").join("d1.txt")),
                "the nested file's stream is listed: {:?}",
                plan.losses
            );
            let outcome = Engine::new(&mut fs)
                .execute(
                    &plan,
                    &skip_decisions(),
                    &journals.path.join("1.journal"),
                    Instant::now(),
                    &mut RunAll,
                )
                .expect("the copy runs");
            assert!(
                !outcome.completed && outcome.failed.is_empty(),
                "what a copy leaves behind keeps it from being complete: {outcome:?}"
            );
            assert_eq!(outcome.losses, plan.losses);
            for (file, bytes) in [("sub/s1.txt", "gamma"), ("sub/deep/d1.txt", "delta")] {
                assert_eq!(
                    std::fs::read_to_string(destination.path.join(file)).expect("the copy"),
                    bytes
                );
            }

            let plan = Engine::new(&mut fs)
                .plan(&Request::Move {
                    sources: vec![src.join("f2.txt")],
                    destination_dir: destination.path.clone(),
                })
                .expect("the move plans");
            assert_eq!(plan.refused.len(), 1, "{plan:?}");
            assert!(plan.steps.is_empty(), "{plan:?}");
            assert_eq!(tree_of(&mut fs, &string_of(&src)), before);
        }

        /// FAT32 and exFAT give files no identity. Copies onto and off such a volume
        /// work all the same, undo holds and removes them by handle, and a move away
        /// from it is refused.
        #[test]
        fn files_without_identities_are_copied_held_and_removed() {
            let Some(volume) = std::env::var_os(FAT_VOLUME) else {
                eprintln!("skipping the files without identities: {FAT_VOLUME} is not set");
                return;
            };
            let local = Root::temp("no_id");
            let stick = Root::new(Path::new(&volume), "no_id");
            let source = local.path.join("pack");
            std::fs::create_dir_all(source.join("inner")).expect("the folders");
            for (file, attributes) in [("one.txt", 0), ("inner/two.txt", FILE_ATTRIBUTE_READONLY)] {
                std::fs::write(source.join(file), file).expect("a file");
                settle(&source.join(file), 1_600_000_000, attributes);
            }
            let mut fs = WinFs::new();
            let journal = |n: usize| local.path.join(format!("{n}.journal"));
            let run = |fs: &mut WinFs, request: Request, n: usize| {
                Engine::new(fs)
                    .execute_request(
                        &request,
                        &skip_decisions(),
                        &journal(n),
                        Instant::now(),
                        &mut RunAll,
                    )
                    .expect("the operation runs")
            };
            let copy = |from: &Path, to: &Path| Request::Copy {
                sources: vec![from.to_path_buf()],
                destination_dir: to.to_path_buf(),
            };

            let outcome = run(&mut fs, copy(&source, &stick.path), 1);
            assert!(outcome.completed, "{outcome:?}");
            let on_stick = stick.path.join("pack");
            let listed = fs.read_dir(&on_stick).expect("the listing");
            assert_eq!(listed.len(), 2, "{listed:?}");
            assert_eq!(
                fs.stat(&on_stick).expect("the folder").identity,
                None,
                "{FAT_VOLUME} must name a folder on a FAT32 or exFAT volume"
            );
            assert!(listed.iter().all(|entry| entry.info.identity.is_none()));

            let back = local.path.join("back");
            std::fs::create_dir(&back).expect("a folder");
            let outcome = run(&mut fs, copy(&on_stick, &back), 2);
            assert!(outcome.completed, "{outcome:?}");
            assert_eq!(
                std::fs::read_to_string(back.join("pack/inner/two.txt")).expect("the copy"),
                "inner/two.txt"
            );

            let outcome = run(
                &mut fs,
                Request::Move {
                    sources: vec![on_stick.clone()],
                    destination_dir: back.clone(),
                },
                3,
            );
            assert_eq!(outcome.refused.len(), 1, "{outcome:?}");
            let hold = fs.hold(&on_stick.join("one.txt")).expect("a hold");
            assert_eq!(hold.identity, None);
            std::fs::write(on_stick.join("one.txt"), b"x").expect_err("held");
            fs.release_hold(hold);

            let undone =
                undo(&mut fs, &journal(1), &journal(4), Instant::now()).expect("the undo runs");
            assert!(undone.completed, "{undone:?}");
            assert!(!on_stick.exists());
        }

        /// An ordinary folder moves onto FAT, its sources go only then, and undo brings it
        /// back with its dates and attributes.
        #[test]
        fn a_folder_moves_onto_fat_and_back() {
            let Some(volume) = std::env::var_os(FAT_VOLUME) else {
                eprintln!("skipping the move onto FAT: {FAT_VOLUME} is not set");
                return;
            };
            let local = Root::temp("onto_fat");
            let stick = Root::new(Path::new(&volume), "onto_fat");
            let source = local.path.join("pack");
            std::fs::create_dir_all(source.join("inner")).expect("the folders");
            for (file, attributes) in [
                ("one.txt", 0),
                ("inner/two.txt", FILE_ATTRIBUTE_READONLY),
                ("inner/three.txt", FILE_ATTRIBUTE_HIDDEN),
            ] {
                std::fs::write(source.join(file), file).expect("a file");
                settle(&source.join(file), 1_600_000_000, attributes);
            }
            settle(&source.join("inner"), 1_600_100_000, FILE_ATTRIBUTE_HIDDEN);
            settle(&source, 1_600_200_000, 0);
            let mut fs = WinFs::new();
            let before = tree_of(&mut fs, &string_of(&source));
            let journal = |n: usize| local.path.join(format!("{n}.journal"));

            let outcome = Engine::new(&mut fs)
                .execute_request(
                    &Request::Move {
                        sources: vec![source.clone()],
                        destination_dir: stick.path.clone(),
                    },
                    &skip_decisions(),
                    &journal(1),
                    Instant::now(),
                    &mut RunAll,
                )
                .expect("the move runs");
            assert!(outcome.completed, "{outcome:?}");
            assert!(!source.exists());
            let moved = stick.path.join("pack");
            for file in ["one.txt", "inner/two.txt", "inner/three.txt"] {
                assert_eq!(
                    std::fs::read_to_string(moved.join(file)).expect("the moved file"),
                    file
                );
            }
            let undone =
                undo(&mut fs, &journal(1), &journal(2), Instant::now()).expect("the undo runs");
            assert!(undone.completed, "{undone:?}");
            assert!(!moved.exists());
            assert_eq!(tree_of(&mut fs, &string_of(&source)), before);
        }

        /// Gates 9 and 10 on the disk: whatever call the change lands behind, a source
        /// that changed after it was copied is never deleted.
        fn a_changed_source_stays(tag: &str, change: fn(&Path) -> io::Result<()>) {
            let root = Root::temp(tag);
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut build = || SplitVolume::new(disk.build(), &roots.dst);
            let scenario = move_file(&roots);
            let probe = probe_scenario(&scenario, &mut build);
            let deletion = *probe
                .remove_via_calls
                .last()
                .expect("the clean run deletes its source");
            let source = PathBuf::from(&roots.src).join("f2.txt");
            let moved = PathBuf::from(&roots.dst).join("f2.txt");
            for n in 1..=probe.total_calls + 2 {
                let context = format!("{tag} n={n} (deletion at {deletion})");
                let mut fs = build();
                let refused = std::cell::Cell::new(false);
                let mut swap = || {
                    if source.exists() {
                        refused.set(change(&source).is_err());
                    }
                };
                let mut fault = FaultFs::new(&mut fs);
                fault.after_call(n, &mut swap);
                let _outcome = run_on(&mut fault, &scenario);
                let moved = std::fs::read(&moved).ok();
                match std::fs::read(&source) {
                    Ok(bytes) if refused.get() => assert_eq!(bytes, b"beta", "{context}"),
                    Ok(bytes) => assert_eq!(bytes, b"changed", "{context}"),
                    // Gone: the hold kept the change out, the change came before the copy,
                    // or there was nothing left to change.
                    Err(_) if refused.get() || n >= deletion => {
                        assert_eq!(moved.as_deref(), Some(&b"beta"[..]), "{context}");
                    }
                    Err(_) => assert_eq!(moved.as_deref(), Some(&b"changed"[..]), "{context}"),
                }
            }
        }

        #[test]
        fn a_source_edited_mid_move_is_never_deleted() {
            a_changed_source_stays("edited", |source| std::fs::write(source, b"changed"));
        }

        #[test]
        fn a_source_swapped_mid_move_is_never_deleted() {
            a_changed_source_stays("swapped", |source| {
                let other = source.with_extension("new");
                std::fs::write(&other, b"changed")?;
                std::fs::rename(&other, source).inspect_err(|_| {
                    let _ = std::fs::remove_file(&other);
                })
            });
        }

        /// The fixture is what the sweeps say it is.
        #[test]
        fn the_seeded_tree_has_its_attributes_and_streams() {
            let root = Root::temp("seed");
            let disk = one_volume(&root);
            let mut fs = disk.build();
            let src = disk.source.join("src");
            let attributes = |path: &str| {
                std::fs::metadata(src.join(path))
                    .expect("seeded")
                    .file_attributes()
            };
            assert!(attributes("sub") & FILE_ATTRIBUTE_HIDDEN != 0);
            assert!(attributes("sub/deep") & FILE_ATTRIBUTE_READONLY != 0);
            assert!(attributes("sub/s1.txt") & FILE_ATTRIBUTE_READONLY != 0);
            let nested = fs.stat(&src.join("sub/deep/d1.txt")).expect("stat");
            assert!(nested.has_alt_streams);
            assert_eq!(nested.times.created, 1_600_300_000);
        }

        // ---- links in the way, through the whole engine ----

        /// A folder outside the operation, with a file nothing may touch.
        fn outside(root: &Root) -> PathBuf {
            let outside = root.path.join("outside");
            std::fs::create_dir_all(&outside).expect("the folder outside");
            std::fs::write(outside.join("precious.txt"), b"precious").expect("its file");
            outside
        }

        fn assert_untouched(outside: &Path) {
            let names: Vec<_> = std::fs::read_dir(outside)
                .expect("the folder outside is still there")
                .map(|entry| entry.expect("an entry").file_name())
                .collect();
            assert_eq!(names, ["precious.txt"]);
            assert_eq!(
                std::fs::read(outside.join("precious.txt")).expect("its file"),
                b"precious"
            );
        }

        fn is_junction(path: &Path) -> bool {
            WinFs::new()
                .stat(path)
                .is_ok_and(|info| info.reparse == Some(Reparse::Junction))
        }

        #[test]
        fn a_junction_inside_a_folder_moved_between_volumes_stays_and_its_target_survives() {
            let root = Root::temp("junction_apart");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut fs = SplitVolume::new(disk.build(), &roots.dst);
            let outside = outside(&root);
            let link = disk.source.join("src").join("sub").join("link");
            junction(&link, &outside);
            let request = move_folder(&roots).request;
            let plan = Engine::new(&mut fs).plan(&request).expect("the move plans");
            assert!(
                plan.refused
                    .iter()
                    .any(|item| item.path == link
                        && item.refusal == Refusal::Reparse(Reparse::Junction)),
                "{:?}",
                plan.refused
            );
            let outcome = run_on(&mut fs, &move_folder(&roots)).expect("the move runs");
            assert_untouched(&outside);
            assert!(is_junction(&link), "the link stays where it was");
            let moved = PathBuf::from(&roots.dst).join("sub");
            assert!(!moved.join("link").exists());
            assert_eq!(
                std::fs::read(moved.join("s1.txt")).expect("the rest moved"),
                b"gamma"
            );
            assert!(outcome.deleted_sources >= 1, "{outcome:?}");
        }

        #[test]
        fn a_junction_inside_a_folder_moved_on_one_volume_goes_along_as_a_link() {
            let root = Root::temp("junction_along");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut fs = disk.build();
            let outside = outside(&root);
            junction(&disk.source.join("src/sub/link"), &outside);
            let outcome = run_on(&mut fs, &move_folder(&roots)).expect("the move runs");
            assert!(outcome.completed, "{outcome:?}");
            let moved = PathBuf::from(&roots.dst).join("sub");
            assert!(is_junction(&moved.join("link")));
            assert_untouched(&outside);
        }

        #[test]
        fn a_folder_never_merges_into_a_junction_of_its_name() {
            let root = Root::temp("junction_merge");
            let disk = one_volume(&root);
            let roots = disk.roots();
            for scenario in [copy_folder(&roots), move_folder(&roots)] {
                let mut fs = SplitVolume::new(disk.build(), &roots.dst);
                let outside = outside(&root);
                junction(&PathBuf::from(&roots.dst).join("sub"), &outside);
                let plan = Engine::new(&mut fs)
                    .plan(&scenario.request)
                    .expect("the request plans");
                assert!(plan.steps.is_empty(), "{}: {plan:?}", scenario.name);
                assert_eq!(plan.refused[0].refusal, Refusal::DestinationIsLink);
                assert_untouched(&outside);
            }
        }

        /// Gate 16: the destination becomes a junction while the plan waits.
        #[test]
        fn a_destination_swapped_for_a_junction_is_not_written_through() {
            let root = Root::temp("junction_swap");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut fs = disk.build();
            let outside = outside(&root);
            let scenario = copy_folder(&roots);
            let plan = Engine::new(&mut fs)
                .plan(&scenario.request)
                .expect("the copy plans");
            let dst = PathBuf::from(&roots.dst);
            std::fs::rename(&dst, dst.with_extension("old")).expect("the folder makes way");
            junction(&dst, &outside);
            let outcome = Engine::new(&mut fs)
                .execute(
                    &plan,
                    &skip_decisions(),
                    Path::new(&roots.journal),
                    Instant::now(),
                    &mut RunAll,
                )
                .expect("the run reports");
            assert!(!outcome.completed);
            assert_eq!(outcome.copied + outcome.created_dirs, 0, "{outcome:?}");
            assert_untouched(&outside);
        }

        /// The originals went, and their folder is a junction to the copies now. What undo
        /// finds at their paths is the copies themselves.
        #[test]
        fn undoing_a_copy_does_not_take_the_copy_for_its_original() {
            let root = Root::temp("junction_undo");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut fs = disk.build();
            let outcome = run_on(&mut fs, &copy_folder(&roots)).expect("the copy runs");
            assert!(outcome.completed, "{outcome:?}");
            let source = disk.source.join("src").join("sub");
            let copies = PathBuf::from(&roots.dst).join("sub");
            std::fs::rename(&source, root.path.join("elsewhere")).expect("the originals go");
            junction(&source, &copies);
            let undone = undo(
                &mut fs,
                Path::new(&roots.journal),
                Path::new(&roots.undo_journal),
                Instant::now(),
            )
            .expect("the undo reports");
            assert!(!undone.completed, "{undone:?}");
            for (file, bytes) in [("s1.txt", b"gamma"), ("deep/d1.txt", b"delta")] {
                assert_eq!(std::fs::read(copies.join(file)).expect("the copy"), bytes);
            }
        }

        /// An empty file has no content to begin with, so everything that is known of its
        /// copy comes from somewhere else.
        #[test]
        fn an_empty_file_is_copied_moved_and_brought_back() {
            let root = Root::temp("empty_file");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let source = disk.source.join("src").join("nothing.txt");
            let target = PathBuf::from(&roots.dst).join("nothing.txt");
            for kind in [OpKind::Copy, OpKind::Move] {
                let mut fs = SplitVolume::new(disk.build(), &roots.dst);
                std::fs::write(&source, b"").expect("the empty file");
                settle(&source, 1_600_000_000, FILE_ATTRIBUTE_HIDDEN);
                let before = tree_of(&mut fs, &roots.src);
                let scenario =
                    scenario(&roots, "empty_file", kind, "nothing.txt", &["nothing.txt"]);
                let outcome = run_on(&mut fs, &scenario).expect("it runs");
                assert!(outcome.completed, "{kind:?}: {outcome:?}");
                assert_eq!(std::fs::read(&target).expect("the copy"), b"");
                assert_eq!(source.exists(), kind == OpKind::Copy);
                let undone = undo(
                    &mut fs,
                    Path::new(&roots.journal),
                    Path::new(&roots.undo_journal),
                    Instant::now(),
                )
                .expect("the undo runs");
                assert!(undone.completed, "{kind:?}: {undone:?}");
                assert!(!target.exists());
                assert_eq!(tree_of(&mut fs, &roots.src), before);
            }
        }

        /// A junction can lead back into the folder being moved.
        #[test]
        fn a_destination_that_leads_back_into_the_source_is_refused() {
            let root = Root::temp("junction_loop");
            let disk = one_volume(&root);
            let mut fs = disk.build();
            let sub = disk.source.join("src").join("sub");
            let way_in = root.path.join("way_in");
            junction(&way_in, &sub.join("deep"));
            let plan = Engine::new(&mut fs)
                .plan(&Request::Move {
                    sources: vec![sub.clone()],
                    destination_dir: way_in,
                })
                .expect("the move plans");
            assert!(plan.steps.is_empty(), "{plan:?}");
            assert_eq!(plan.refused[0].refusal, Refusal::DestinationInsideSource);
            assert!(sub.join("deep").join("d1.txt").exists());
        }

        /// Creating a folder cannot copy the folder's own streams, so a move between
        /// volumes leaves such a folder alone.
        #[test]
        fn a_folder_with_a_stream_of_its_own_is_not_moved_between_volumes() {
            let root = Root::temp("folder_stream");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut fs = SplitVolume::new(disk.build(), &roots.dst);
            let src = disk.source.join("src");
            // `create_new`: replacing is refused on a hidden folder, making one is not.
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(src.join("sub:note"))
                .and_then(|mut stream| std::io::Write::write_all(&mut stream, b"about this folder"))
                .expect("a folder's stream");
            let before = tree_of(&mut fs, &roots.src);
            let plan = Engine::new(&mut fs)
                .plan(&move_folder(&roots).request)
                .expect("the move plans");
            assert!(
                plan.refused
                    .iter()
                    .any(|item| item.refusal == Refusal::FolderStreamsNotCopied),
                "{plan:?}"
            );
            let _outcome = run_on(&mut fs, &move_folder(&roots));
            assert_eq!(tree_of(&mut fs, &roots.src), before);
            assert_eq!(
                std::fs::read(src.join("sub:note")).expect("the stream stays"),
                b"about this folder"
            );
        }

        /// Gate 11 on the disk: a file takes the destination's name after planning.
        #[test]
        fn a_destination_taken_after_planning_is_kept() {
            let root = Root::temp("taken");
            let disk = one_volume(&root);
            let roots = disk.roots();
            for (choice, fresh) in [
                (ConflictChoice::Skip, None),
                (ConflictChoice::KeepBoth, Some("f1 (2).txt")),
            ] {
                let mut fs = disk.build();
                let plan = Engine::new(&mut fs)
                    .plan(&copy_file(&roots).request)
                    .expect("the copy plans");
                let dst = PathBuf::from(&roots.dst);
                std::fs::write(dst.join("f1.txt"), b"last second").expect("the newcomer");
                let decisions = Decisions {
                    default: Some(choice),
                    ..Decisions::default()
                };
                Engine::new(&mut fs)
                    .execute(
                        &plan,
                        &decisions,
                        Path::new(&roots.journal),
                        Instant::now(),
                        &mut RunAll,
                    )
                    .expect("the run finishes");
                assert_eq!(
                    std::fs::read(dst.join("f1.txt")).expect("the newcomer stays"),
                    b"last second"
                );
                assert_eq!(dst.join("f1 (2).txt").exists(), fresh.is_some());
            }
        }

        #[test]
        fn a_new_folder_is_made_and_undone() {
            let root = Root::temp("new_folder");
            let disk = one_volume(&root);
            let roots = disk.roots();
            let mut fs = disk.build();
            let made = PathBuf::from(&roots.dst).join("Fresh");
            let outcome = Engine::new(&mut fs)
                .execute_request(
                    &Request::NewFolder {
                        parent: PathBuf::from(&roots.dst),
                        name: "Fresh".to_string(),
                    },
                    &skip_decisions(),
                    Path::new(&roots.journal),
                    Instant::now(),
                    &mut RunAll,
                )
                .expect("the folder is made");
            assert!(outcome.completed && made.is_dir());
            undo(
                &mut fs,
                Path::new(&roots.journal),
                Path::new(&roots.undo_journal),
                Instant::now(),
            )
            .expect("undo runs");
            assert!(!made.exists());
        }
    }
}
