//! The fault-injecting wrapper for the invariant sweeps (M3 task 3, PLAN §9:
//! "the fake and the real adapter proven equivalent against the same suite").
//!
//! [`FaultFs`] wraps ANY [`Fs`] implementation — [`FakeFs`] today, the real
//! `WinFs` adapter of this module at integration — in a call counter with the
//! fake's one-shot fault semantics: [`FaultFs::fail_at`] fails the n-th
//! counted call before it runs, [`FaultFs::crash_at`] lets the n-th call run
//! and then kills the wrapper. The equivalence suite at the bottom of this
//! file is the shared harness: one sweep driver, one assertion set, two
//! fixtures (the fake now, the real adapter at integration), so the fake and
//! the real adapter are proven against the same sweep and the same call
//! ordinals.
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
//!   introspection. What that costs: whole-tree equality and hold-leak
//!   checks stay with the leg that can see them (the fake's own suite in
//!   mdfile-core; the driver here watches a fixed list of source files, the
//!   destination's direct children, and one sentinel file; hold-leaks are
//!   asserted in the equivalence test's `Ok` arms, which have the concrete
//!   fake at hand).
//! - The journal is read the same-process way (`read_journal`), matching
//!   mdfile-core's sweeps. After a crash the inner's pending lines are gone
//!   by its crash model, so what `journal_read` returns is what a fresh
//!   process would see.

use std::io;
use std::path::Path;

use mdfile_core::ops::{
    ContentFingerprint, CopyProgress, DirEntry, FileIdentity, FileInfo, Fs, Hold, Times, VolumeInfo,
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
}

impl<'a> FaultFs<'a> {
    /// Wrap `inner`; the counter starts at zero, no arm is set.
    pub fn new(inner: &'a mut dyn Fs) -> Self {
        FaultFs {
            inner,
            calls: 0,
            arm: None,
            crashed_at: None,
        }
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
        match self.arm {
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
        }
    }
}

/// Every disk call, counted and guarded — the journal included, so a fault
/// hits the journal and the disk alike (the trait's own contract).
impl Fs for FaultFs<'_> {
    fn stat(&mut self, path: &Path) -> io::Result<FileInfo> {
        self.guarded(|inner| inner.stat(path))
    }

    fn read_dir(&mut self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.guarded(|inner| inner.read_dir(path))
    }

    fn volume(&mut self, path: &Path) -> io::Result<VolumeInfo> {
        self.guarded(|inner| inner.volume(path))
    }

    fn fingerprint(&mut self, path: &Path) -> io::Result<ContentFingerprint> {
        self.guarded(|inner| inner.fingerprint(path))
    }

    fn create_dir(&mut self, path: &Path) -> io::Result<FileIdentity> {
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

    fn flush(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.flush(path))
    }

    fn hold(&mut self, path: &Path) -> io::Result<Hold> {
        self.guarded(|inner| inner.hold(path))
    }

    fn remove_via(&mut self, hold: &Hold) -> io::Result<()> {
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

    fn set_dir_times(&mut self, path: &Path, times: Times) -> io::Result<()> {
        self.guarded(|inner| inner.set_dir_times(path, times))
    }

    fn journal_open(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|inner| inner.journal_open(path))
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

// ---- the equivalence suite scaffold --------------------------------------------
//
// The shared sweep driver and its assertion set live here, in `#[cfg(test)]`,
// proven against mdfile-core's [`FakeFs`] in this task. The real-adapter leg
// runs the SAME driver against `WinFs` at integration (see `winfs_factory`
// below for exactly what the coordinator wires): one driver, one assertion
// set, two fixtures — "the fake and the real adapter proven equivalent
// against the same suite" (PLAN §9 task 3).
#[cfg(test)]
mod tests {
    use super::*;
    use mdfile_core::ops::journal::JournalEntry;
    use mdfile_core::ops::{
        ConflictChoice, Decisions, Engine, FakeFs, NTFS, OpKind, Outcome, Record, Request,
        RunError, Step, read_journal, run::RunAll,
    };
    use std::path::PathBuf;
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

    // ---- the scenario descriptor (implementation-agnostic) ----

    /// One sweep scenario: the engine request, what must survive, and where
    /// the run writes. All paths are strings so the real leg can substitute
    /// its temp-directory roots without touching the driver.
    struct Scenario {
        name: &'static str,
        kind: OpKind,
        request: Request,
        /// Source files whose bytes must survive every failure prefix,
        /// unless the durable journal proves a move took them.
        watch_sources: Vec<String>,
        /// A pre-existing destination file that must never change.
        sentinel: String,
        /// The files a finished run places at the destination.
        expected_dest: Vec<String>,
        /// The destination directory, for the child-enumeration checks.
        dest_dir: String,
        /// The journal the run writes.
        journal_path: String,
    }

    fn copy_scenario() -> Scenario {
        Scenario {
            name: "sweep_copy_file",
            kind: OpKind::Copy,
            request: Request::Copy {
                sources: vec![PathBuf::from("C:/src/f1.txt")],
                destination_dir: PathBuf::from("C:/dst"),
            },
            watch_sources: vec![
                "C:/src/f1.txt".to_string(),
                "C:/src/f2.txt".to_string(),
                "C:/src/sub/s1.txt".to_string(),
                "C:/src/sub/deep/d1.txt".to_string(),
            ],
            sentinel: "C:/dst/sentinel.txt".to_string(),
            expected_dest: vec!["C:/dst/f1.txt".to_string()],
            dest_dir: "C:/dst".to_string(),
            journal_path: "J:/ops/1.journal".to_string(),
        }
    }

    fn move_cross_scenario() -> Scenario {
        Scenario {
            name: "sweep_move_cross_volume",
            kind: OpKind::Move,
            request: Request::Move {
                sources: vec![PathBuf::from("C:/src/f2.txt")],
                destination_dir: PathBuf::from("D:/dst"),
            },
            watch_sources: vec![
                "C:/src/f1.txt".to_string(),
                "C:/src/f2.txt".to_string(),
                "C:/src/sub/s1.txt".to_string(),
                "C:/src/sub/deep/d1.txt".to_string(),
            ],
            sentinel: "D:/dst/sentinel.txt".to_string(),
            expected_dest: vec!["D:/dst/f2.txt".to_string()],
            dest_dir: "D:/dst".to_string(),
            journal_path: "J:/ops/1.journal".to_string(),
        }
    }

    fn skip_decisions() -> Decisions {
        Decisions {
            default: Some(ConflictChoice::Skip),
            ..Decisions::default()
        }
    }

    /// One engine run against any [`Fs`], the way the suites drive it.
    fn run_on(fs: &mut dyn Fs, scenario: &Scenario) -> Result<Outcome, RunError> {
        let decisions = skip_decisions();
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
        dest_prints: Vec<(PathBuf, ContentFingerprint)>,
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
            outcome.completed,
            "{}: the clean run must complete",
            scenario.name
        );
        let total_calls = fault.calls();
        // The borrow ends here; the inner fs is read below.

        let dest_after = child_names(&mut fs, &scenario.dest_dir);
        let dest_prints = scenario
            .expected_dest
            .iter()
            .map(|p| {
                let path = PathBuf::from(p);
                let print = fingerprint_of(&mut fs, &path).unwrap_or_else(|| {
                    panic!("{}: the clean run did not place {p}", scenario.name)
                });
                (path, print)
            })
            .collect();
        Probe {
            total_calls,
            source_prints,
            sentinel_print,
            dest_before,
            dest_after,
            dest_prints,
        }
    }

    // ---- the shared invariant assertions (trait reads only) ----

    /// No watched source changed in place, and none is gone unless the
    /// journal proves the move: a durable `Copied` line matching the bytes at
    /// the planned destination, a `DeleteIntent` naming the source, and (when
    /// present) the deletion after its permission. Ported from mdfile-core's
    /// `assert_move_sources_accounted`; the rename leg is not ported because
    /// the scaffold's scenarios rename nothing.
    fn assert_sources_accounted(
        fs: &mut dyn Fs,
        sources: &[(PathBuf, ContentFingerprint)],
        journal_path: &Path,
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
        for (path, was) in sources {
            let norm_path = norm(path);
            match fingerprint_of(fs, path) {
                Some(now) => assert_eq!(&now, was, "{context}: {norm_path} changed in place"),
                None => {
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
        assert_eq!(
            fingerprint_of(fs, Path::new(&scenario.sentinel)),
            Some(probe.sentinel_print.clone()),
            "{context}: the destination sentinel changed"
        );
        let reported_uncertain = |outcome: &Outcome, child: &str| {
            outcome.uncertain.iter().any(|p| {
                p.file_name()
                    .is_some_and(|name| name.to_string_lossy() == child)
            })
        };
        match result {
            Ok(outcome) => {
                assert_sources_accounted(fs, &probe.source_prints, journal_path, context);
                let children = child_names(fs, &scenario.dest_dir);
                if outcome.completed {
                    assert_eq!(
                        children, probe.dest_after,
                        "{context}: completed, but the destination is not the finished tree"
                    );
                    for (path, print) in &probe.dest_prints {
                        assert_eq!(
                            fingerprint_of(fs, path),
                            Some(print.clone()),
                            "{context}: the finished copy {} differs",
                            path.display()
                        );
                    }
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
                                || reported_uncertain(outcome, child),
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
                assert_sources_accounted(fs, &probe.source_prints, journal_path, context);
                for child in child_names(fs, &scenario.dest_dir) {
                    assert!(
                        probe.dest_before.contains(&child)
                            || probe.dest_after.contains(&child)
                            || reported_uncertain(partial, &child),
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
                assert_sources_accounted(fs, &probe.source_prints, journal_path, context);
            }
            Err(RunError::Plan(_)) => {
                // The fault landed in planning: nothing was written and no
                // journal exists.
                assert_eq!(
                    child_names(fs, &scenario.dest_dir),
                    probe.dest_before,
                    "{context}: a planning failure must leave the destination untouched"
                );
                assert_sources_accounted(fs, &probe.source_prints, journal_path, context);
                assert!(
                    records.is_empty(),
                    "{context}: a planning failure must not leave a journal"
                );
            }
            Err(other) => panic!("{context}: unexpected run error {other:?}"),
        }
    }

    // ---- THE SHARED SWEEP DRIVER ----

    /// Acceptance gate 1, implementation-agnostic: one clean run fixes the
    /// call count and the finished shape; then, for every n of
    /// `1..=total + 2`, a fresh fixture is built, [`FaultFs::fail_at`] arms
    /// the n-th call, the SAME engine request runs, and the invariant
    /// assertions classify the outcome — exactly the shape of mdfile-core's
    /// `fail_sweep`. The real leg calls this with its own fixture and
    /// scenarios at integration (`winfs_factory` above); nothing here knows
    /// which implementation sits underneath.
    fn sweep_fail_every_call<F: Fs>(scenario: &Scenario, build: &mut dyn FnMut() -> F) {
        let probe = probe_scenario(scenario, build);
        for n in 1..=probe.total_calls + 2 {
            let context = format!("{} n={n}", scenario.name);
            let mut fs = build();
            let mut fault = FaultFs::new(&mut fs);
            fault.fail_at(n);
            let result = run_on(&mut fault, scenario);
            fault.disarm();
            // The borrow ends here; the inner fs is read below.
            classify_and_assert(&mut fs, scenario, &probe, &context, &result);
        }
    }

    // ---- the proven scenarios (task 3's legs) ----

    #[test]
    fn sweep_copy_file_on_the_shared_driver() {
        sweep_fail_every_call(&copy_scenario(), &mut fake_copy_fixture);
    }

    #[test]
    fn sweep_move_cross_volume_on_the_shared_driver() {
        sweep_fail_every_call(&move_cross_scenario(), &mut fake_move_cross_fixture);
    }

    // ---- the ordinal equivalence proof ----

    /// The proof the suite stands on: `fail_at(n)` on the WRAPPER and
    /// `fail_at(n)` on the bare fake fire the SAME ordinal — same results,
    /// same final counters — for every n of the sweep range, and the
    /// wrapper's injected call is counted but never delegated. The wrapper's
    /// numbering IS the fake's.
    #[test]
    fn fault_at_n_matches_the_fake_fail_at_n() {
        let scenario = copy_scenario();
        let probe = probe_scenario(&scenario, &mut fake_copy_fixture);
        for n in 1..=probe.total_calls + 2 {
            let context = format!("equivalence n={n}");
            // Leg A: the fake's own arm.
            let mut fake = fake_copy_fixture();
            fake.fail_at(n);
            let with_fake = run_on(&mut fake, &scenario);
            fake.disarm();
            // Leg B: the wrapper's arm over an unarmed fake.
            let mut inner = fake_copy_fixture();
            let mut fault = FaultFs::new(&mut inner);
            fault.fail_at(n);
            let with_wrapper = run_on(&mut fault, &scenario);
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
        let scenario = move_cross_scenario();
        let probe = probe_scenario(&scenario, &mut fake_move_cross_fixture);
        // The crash baseline is the DURABLE world, not the seeded one: the
        // fake's crash model collapses unflushed data (the fixture's named
        // stream on f2.txt is unflushed and is lost), so the sources' honest
        // post-crash content is what a fixture holds after its own crash.
        let mut crashed_fixture = fake_move_cross_fixture();
        crashed_fixture.crash();
        let crash_prints: Vec<(PathBuf, ContentFingerprint)> = scenario
            .watch_sources
            .iter()
            .map(|p| {
                let path = PathBuf::from(p);
                let print = fingerprint_of(&mut crashed_fixture, &path)
                    .unwrap_or_else(|| panic!("{name}: the crashed fixture lost {p}"));
                (path, print)
            })
            .collect();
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
            // The power goes: the fake's own crash model applies.
            fake.crash();
            assert_eq!(
                fake.holds_active(),
                0,
                "{context}: the crash released every hold"
            );
            assert_sources_accounted(
                &mut fake,
                &crash_prints,
                Path::new(&scenario.journal_path),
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
    /// the last call, arm the torn tail, and the raw lines differ from the
    /// intact read exactly by the truncated last line, which `read_journal`'s
    /// checksum parse then drops.
    #[test]
    fn crash_and_torn_tail_compose_through_the_wrapper() {
        let scenario = move_cross_scenario();
        let probe = probe_scenario(&scenario, &mut fake_move_cross_fixture);
        let mut fake = fake_move_cross_fixture();
        let mut fault = FaultFs::new(&mut fake);
        fault.crash_at(probe.total_calls);
        let _outcome = run_on(&mut fault, &scenario);
        fault.disarm();
        // The borrow ends here; the inner fs is read below.
        fake.crash();
        fake.crash_torn_journal();
        let journal = Path::new(&scenario.journal_path);
        let torn = fake.journal_read(journal).expect("the torn journal reads");
        let torn_records = read_journal(&mut fake, journal).expect("the torn journal parses");
        // A second crash is idempotent on the collapsed content and clears
        // the torn flag, so the next read is the intact one.
        fake.crash();
        let full = fake.journal_read(journal).expect("the full journal reads");
        let full_records = read_journal(&mut fake, journal).expect("the full journal parses");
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
            let _ = fs.set_dir_times(Path::new("C:/d"), Times::default());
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
    // ---- the real-adapter leg (integration, PLAN §9 task 3) ----
    //
    // The SAME driver and assertions, with `WinFs` — the real Windows
    // adapter — underneath. Each per-n rebuild resets a temp fixture tree
    // with std and hands the driver a fresh adapter, so the sweep exercises
    // CopyFile2, the real journal storage and the real identity queries at
    // every failure ordinal. Crash legs stay fake-only: a real process kill
    // is task 9's spawned child. Nothing outside the temp tree is touched.

    /// A temp root that cleans up after itself, whichever way the test ends.
    struct RealRoot {
        path: PathBuf,
    }

    impl RealRoot {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdfile_win_t3_eq_{}_{}",
                std::process::id(),
                tag
            ));
            let _ = std::fs::remove_dir_all(&path);
            RealRoot { path }
        }
    }

    impl Drop for RealRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// The source tree and destination sentinel of the sweep, in std form.
    fn seed_real_tree(root: &Path) {
        std::fs::create_dir_all(root.join("src/sub/deep")).expect("seed the source dirs");
        std::fs::create_dir_all(root.join("dst")).expect("seed the destination");
        std::fs::create_dir_all(root.join("ops")).expect("seed the journal dir");
        std::fs::write(root.join("src/f1.txt"), b"alpha").expect("seed f1");
        std::fs::write(root.join("src/f2.txt"), b"beta").expect("seed f2");
        std::fs::write(root.join("src/sub/s1.txt"), b"gamma").expect("seed s1");
        std::fs::write(root.join("src/sub/deep/d1.txt"), b"delta").expect("seed d1");
        std::fs::write(root.join("dst/sentinel.txt"), b"keep me").expect("seed the sentinel");
    }

    fn string_of(path: &Path) -> String {
        path.to_string_lossy().to_string()
    }

    #[cfg(windows)]
    #[test]
    fn sweep_fail_every_call_against_winfs_copy_file() {
        let root = RealRoot::new("copy");
        let src = root.path.join("src");
        let dst = root.path.join("dst");
        let journal = root.path.join("ops").join("1.journal");
        let mut build = || {
            let _ = std::fs::remove_dir_all(&root.path);
            seed_real_tree(&root.path);
            crate::ops::WinFs::new()
        };
        let scenario = Scenario {
            name: "sweep_copy_file_winfs",
            kind: OpKind::Copy,
            request: Request::Copy {
                sources: vec![src.join("f1.txt")],
                destination_dir: dst.clone(),
            },
            watch_sources: vec![
                string_of(&src.join("f1.txt")),
                string_of(&src.join("f2.txt")),
                string_of(&src.join("sub/s1.txt")),
                string_of(&src.join("sub/deep/d1.txt")),
            ],
            sentinel: string_of(&dst.join("sentinel.txt")),
            expected_dest: vec![string_of(&dst.join("f1.txt"))],
            dest_dir: string_of(&dst),
            journal_path: string_of(&journal),
        };
        sweep_fail_every_call(&scenario, &mut build);
    }

    /// A second volume's mount root, when the machine has one: the
    /// cross-volume leg needs a destination the source's volume does not
    /// hold. Local fixed drives only — network shares and removable media
    /// are task 9's matrix.
    #[cfg(windows)]
    fn second_fixed_volume_after(skip: &str) -> Option<String> {
        for letter in b'A'..=b'Z' {
            let volume = format!("{}:", letter as char);
            if volume == skip {
                continue;
            }
            if std::fs::metadata(format!("{volume}\\")).is_ok() {
                return Some(volume);
            }
        }
        None
    }

    #[cfg(windows)]
    #[test]
    fn sweep_fail_every_call_against_winfs_move_cross_volume() {
        let source_volume = string_of(&std::env::temp_dir())[..2].to_string();
        let Some(dest_volume) = second_fixed_volume_after(&source_volume) else {
            // One-volume machine: the cross-volume real leg has nowhere to
            // move to. The fake leg proves the driver; the real leg's copy
            // sweep above proves the adapter's fault surface.
            eprintln!("skipping the cross-volume real leg: no second volume");
            return;
        };
        let source_root = RealRoot::new("move_src");
        // The destination lives on the second volume, in its own tree, in
        // std form — `RealRoot` is pinned to the temp directory.
        let dest_root = PathBuf::from(format!(
            "{dest_volume}/mdfile_win_t3_eq_{}_move_dst",
            std::process::id()
        ));
        let _dest_cleanup = DestRootCleanup(dest_root.clone());
        let src = source_root.path.join("src");
        let dst = dest_root.join("dst");
        let journal = dest_root.join("ops").join("1.journal");
        let mut build = || {
            let _ = std::fs::remove_dir_all(&source_root.path);
            let _ = std::fs::remove_dir_all(&dest_root);
            seed_real_tree(&source_root.path);
            std::fs::create_dir_all(&dst).expect("seed the destination");
            std::fs::create_dir_all(dest_root.join("ops")).expect("seed the journal dir");
            std::fs::write(dst.join("sentinel.txt"), b"keep me").expect("seed the sentinel");
            crate::ops::WinFs::new()
        };
        let scenario = Scenario {
            name: "sweep_move_cross_volume_winfs",
            kind: OpKind::Move,
            request: Request::Move {
                sources: vec![src.join("f2.txt")],
                destination_dir: dst.clone(),
            },
            watch_sources: vec![
                string_of(&src.join("f1.txt")),
                string_of(&src.join("f2.txt")),
                string_of(&src.join("sub/s1.txt")),
                string_of(&src.join("sub/deep/d1.txt")),
            ],
            sentinel: string_of(&dst.join("sentinel.txt")),
            expected_dest: vec![string_of(&dst.join("f2.txt"))],
            dest_dir: string_of(&dst),
            journal_path: string_of(&journal),
        };
        sweep_fail_every_call(&scenario, &mut build);
    }

    /// Best-effort cleanup for a destination tree off the temp directory.
    #[cfg(windows)]
    struct DestRootCleanup(PathBuf);

    #[cfg(windows)]
    impl Drop for DestRootCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
