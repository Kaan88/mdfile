//! The operation engine's invariant suite (PLAN §5.4, acceptance gate 1 of the
//! review's §4: "fail every filesystem call in sequence").
//!
//! For every operation kind the sweeps fail (and, separately, crash at) the
//! n-th [`Fs`](super::fs::Fs) call for every n of an uninterrupted run and
//! assert, after any prefix:
//!
//! - no source is gone unless its copy was flushed and confirmed (a durable
//!   `DeleteIntent` precedes every disappearance, and the verified copy is on
//!   disk with matching content);
//! - no uncertain file is silently destroyed and no incomplete copy is
//!   reported as complete (a `Copied` line always matches the bytes on disk);
//! - no file is ever lost in place of one that was there (sentinels and
//!   sources keep their bytes);
//! - the journal describes exactly what was done (header, plan, completions,
//!   deletions in order, `Done` agreeing with the outcome);
//! - undo after any prefix restores the starting tree or says precisely what
//!   it could not (everything left over is reported `Kept` with a reason).
//!
//! Review §4 rows touched here: 1 (fail every call), 3 (apparent size is never
//! proof of completion), 8 (a torn journal tail is dropped, recovery stays
//! safe), 11 (conflict decisions skip/keep-both/replace), 12 (undo preserves an
//! edited copy), 17 (case-only rename), 24 (cancel at start, between and after
//! the work), 25 (partially — see the gaps below), 33 (partially — undo twice
//! changes nothing more).
//!
//! ---- honest gaps (assertions deliberately weakened or absent) ----
//!
//! 1. Acceptance 16 (a destination parent exchanged for a junction while a
//!    conflict dialog is open) cannot be simulated on this fake: nothing can
//!    mutate the tree between the planner's questions and the runner's steps.
//!    What is pinned here is the identity-based refusal and the recorded
//!    parent identities; the exchange itself needs the real adapter.
//! 2. Acceptance 25 (a child added to the source folder during a move) needs
//!    concurrent mutation; the fake is single-threaded. The engine's
//!    `remove_dir_if_empty` refusal models the outcome; the race is not
//!    simulated.
//! 3. The brief expected folder-into-itself to fail planning; the pinned
//!    planner refuses by listing (`Refusal::DestinationInsideSource`) and
//!    writes nothing. The test pins the listed-refusal behaviour.
//! 4. Stream loss on a plain copy to FAT32: the pinned planner refuses streams
//!    only for moves, and reports a copy's loss through `plan.losses`
//!    (`Loss { path, reason }`) rather than a refusal. The test pins both the
//!    listed loss and the dropped stream (`stream_count` 0) on the copy.
//! 5. On `Err(RunError::Journal)` a moved source is asserted "present and
//!    intact, or absent and fully accounted (durable `DeleteIntent` before any
//!    `SourceDeleted`, verified copy matching on disk)" — the brief's "every
//!    source still present" is unsound: the journal can legitimately fail
//!    after a fully journalled deletion (e.g. on the `Done` line).
//! 6. Holds are not asserted after `Err(RunError::Journal)`: the runner may
//!    return early without releasing them; either behaviour is safe.
//! 7. The cancel test sweeps flow-call numbers instead of pinning one: how
//!    often the runner consults `JobControl` is its choice. The exact
//!    between-steps state is asserted whenever exactly one file finished.
//! 8. The changed-copy undo reason accepts "changed" or "different": which
//!    applies depends on whether the fake's `write_file` keeps the identity.
//! 9. The taken-old-name undo reports the kept path where the entry now sits
//!    (the intermediate name), per undo's `action_path`; the test asserts the
//!    occupant survives and the entry is not lost, at whatever name.
//! 10. After a crash the run continues over the collapsed state, so the
//!     `Outcome` it returns is not asserted; the durable journal and the tree
//!     are.
//! 11. Undo of an uncertain real-name file is covered by filtering the
//!     outcome's uncertain list; linking those to undo's `Kept` report needs
//!     the recovery reconciliation table (a later slice), so those files are
//!     exempted, not checked.
//! 12. Acceptance 8's "tear each record" is approximated by one torn tail;
//!     acceptance 33's recovery-reconcile-then-undo is approximated by undoing
//!     twice (the reconciliation table is a later slice).

use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn t0() -> Instant {
    Instant::now()
}

// ---- fixtures (identical every time: no randomness, no clock) ----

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

fn fixture_copy() -> FakeFs {
    let mut fake = FakeFs::new();
    fake.mount("C:", NTFS, 1_000_000_000);
    fake.mount("J:", NTFS, 1_000_000);
    seed_source(&mut fake);
    fake.create_dir("C:/dst");
    fake.write_file("C:/dst/sentinel.txt", b"keep me".to_vec());
    fake
}

fn fixture_move_cross() -> FakeFs {
    let mut fake = FakeFs::new();
    fake.mount("C:", NTFS, 1_000_000_000);
    fake.mount("D:", NTFS, 1_000_000_000);
    fake.mount("J:", NTFS, 1_000_000);
    seed_source(&mut fake);
    fake.create_dir("D:/dst");
    fake.write_file("D:/dst/sentinel.txt", b"keep me".to_vec());
    fake
}

fn fixture_move_same() -> FakeFs {
    let mut fake = FakeFs::new();
    fake.mount("C:", NTFS, 1_000_000_000);
    fake.mount("J:", NTFS, 1_000_000);
    seed_source(&mut fake);
    fake.create_dir("C:/dst");
    fake
}

fn fixture_fat_free(free: u64) -> FakeFs {
    let mut fake = FakeFs::new();
    fake.mount("C:", NTFS, 1_000_000_000);
    fake.mount("E:", FAT32, free);
    fake.mount("J:", NTFS, 1_000_000);
    seed_source(&mut fake);
    fake.create_dir("E:/dst");
    fake
}

fn fixture_fat() -> FakeFs {
    fixture_fat_free(1_000_000_000)
}

fn fixture_opaque() -> FakeFs {
    let mut fake = FakeFs::new();
    fake.mount("C:", NTFS, 1_000_000_000);
    fake.mount("N:", OPAQUE_SHARE, 1_000_000_000);
    fake.mount("J:", NTFS, 1_000_000);
    seed_source(&mut fake);
    fake.create_dir("N:/dst");
    fake.write_file("N:/remote.txt", b"far".to_vec());
    fake
}

fn journal(n: usize) -> PathBuf {
    PathBuf::from(format!("J:/ops/{n}.journal"))
}

// ---- request and run helpers ----

fn copy_req(sources: &[&str], destination_dir: &str) -> Request {
    Request::Copy {
        sources: sources.iter().map(PathBuf::from).collect(),
        destination_dir: PathBuf::from(destination_dir),
    }
}

fn move_req(sources: &[&str], destination_dir: &str) -> Request {
    Request::Move {
        sources: sources.iter().map(PathBuf::from).collect(),
        destination_dir: PathBuf::from(destination_dir),
    }
}

fn choice_decisions(choice: ConflictChoice) -> Decisions {
    Decisions {
        default: Some(choice),
        ..Decisions::default()
    }
}

fn skip_decisions() -> Decisions {
    choice_decisions(ConflictChoice::Skip)
}

fn do_run(
    fake: &mut FakeFs,
    request: &Request,
    decisions: &Decisions,
    journal_path: &Path,
) -> Result<Outcome, RunError> {
    let mut engine = Engine::new(fake);
    engine.execute_request(request, decisions, journal_path, t0(), &mut run::RunAll)
}

/// Cancels from the k-th `JobControl::flow` call on.
struct CancelAfter {
    from: usize,
    seen: usize,
}

impl JobControl for CancelAfter {
    fn flow(&mut self) -> Flow {
        self.seen += 1;
        if self.seen >= self.from {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }
}

// ---- tree helpers ----

/// Path strings compared separator-agnostically (the fake may store either).
fn norm(path: &str) -> String {
    path.replace('\\', "/")
}

fn under(path: &str, prefix: &str) -> bool {
    let path = norm(path);
    let prefix = norm(prefix);
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

fn tree_under(tree: &[fake::FakePathInfo], prefix: &str) -> Vec<fake::FakePathInfo> {
    tree.iter()
        .filter(|info| under(&info.path, prefix))
        .cloned()
        .collect()
}

fn drop_under(tree: &[fake::FakePathInfo], prefix: &str) -> Vec<fake::FakePathInfo> {
    tree.iter()
        .filter(|info| !under(&info.path, prefix))
        .cloned()
        .collect()
}

/// The tree without the journal volume, so whole-tree comparisons ignore the
/// journal files the runs themselves write on `J:`.
fn tree_without_journal(tree: &[fake::FakePathInfo]) -> Vec<fake::FakePathInfo> {
    tree.iter()
        .filter(|info| !under(&info.path, "J:"))
        .cloned()
        .collect()
}

fn info_of(tree: &[fake::FakePathInfo], path: &str) -> fake::FakePathInfo {
    tree.iter()
        .find(|info| norm(&info.path) == norm(path))
        .unwrap_or_else(|| panic!("{path} is not in the tree"))
        .clone()
}

/// A subtree with every path rewritten from one root to another (the expected
/// destination of a copied or renamed subtree).
fn retarget_tree(tree: &[fake::FakePathInfo], from: &str, to: &str) -> Vec<fake::FakePathInfo> {
    tree.iter()
        .map(|info| {
            let mut copy = info.clone();
            let path = norm(&info.path);
            let from_norm = norm(from);
            let rest = if path == from_norm {
                Some("")
            } else {
                path.strip_prefix(&format!("{from_norm}/"))
            };
            if let Some(rest) = rest {
                copy.path = if rest.is_empty() {
                    norm(to)
                } else {
                    format!("{}/{}", norm(to), rest)
                };
            }
            copy
        })
        .collect()
}

/// Copies are new files: identities differ, everything else must match.
fn without_identity(tree: &[fake::FakePathInfo]) -> Vec<fake::FakePathInfo> {
    tree.iter()
        .map(|info| {
            let mut copy = info.clone();
            copy.identity = None;
            copy
        })
        .collect()
}

fn contents_at(fake: &FakeFs, path: &str) -> Vec<u8> {
    fake.contents(Path::new(path))
        .unwrap_or_else(|| panic!("{path} has no content"))
}

/// Every source file's bytes, captured before the run arms its fault.
fn contents_under(fake: &FakeFs, root: &str) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for info in tree_under(&fake.tree(), root) {
        if !info.is_dir
            && let Some(bytes) = fake.contents(Path::new(&info.path))
        {
            out.insert(norm(&info.path), bytes);
        }
    }
    out
}

fn journal_records(fake: &mut FakeFs, path: &Path) -> Vec<journal::JournalEntry> {
    read_journal(fake, path).unwrap_or_default()
}

fn plan_of(records: &[journal::JournalEntry]) -> Option<Vec<Step>> {
    records.iter().find_map(|entry| match &entry.record {
        Record::Plan { steps } => Some(steps.clone()),
        _ => None,
    })
}

fn record_position(
    records: &[journal::JournalEntry],
    pred: impl Fn(&Record) -> bool,
) -> Option<usize> {
    records.iter().position(|entry| pred(&entry.record))
}

fn assert_sources_intact(fake: &FakeFs, before: &[fake::FakePathInfo], root: &str) {
    assert_eq!(
        tree_under(&fake.tree(), root),
        tree_under(before, root),
        "the source tree {root} was disturbed"
    );
}

// ---- shared invariant helpers ----

/// The journal describes exactly what was done (PLAN §5.4).
fn assert_journal_describes_outcome(
    fake: &mut FakeFs,
    journal_path: &Path,
    outcome: &Outcome,
    expected_kind: OpKind,
    dest_root: &str,
    pre_existing: &[&str],
) {
    let records = journal_records(fake, journal_path);
    if records.is_empty() {
        // The job never got a journal open; nothing is described and nothing
        // may have been written (the callers' tree assertions check that).
        return;
    }
    assert!(
        matches!(&records[0].record, Record::Header { kind } if *kind == expected_kind),
        "the journal must open with a {expected_kind:?} header, got {:?}",
        records[0].record
    );
    let plan_steps: Vec<Step> = match &records[1].record {
        Record::Plan { steps } => steps.clone(),
        other => panic!("the second journal record must be the plan, got {other:?}"),
    };

    // Where each copy step actually wrote (a keep-both retarget moves it).
    let mut actual_dest: Vec<Option<PathBuf>> = plan_steps
        .iter()
        .map(|step| match step {
            Step::CopyFile { destination, .. } => Some(destination.clone()),
            _ => None,
        })
        .collect();
    let mut copied: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut renamed_to: Vec<String> = Vec::new();
    for entry in &records {
        match &entry.record {
            Record::Copied {
                step, fingerprint, ..
            } => {
                assert!(
                    plan_steps.get(*step).is_some(),
                    "the journal copied step {step}, which the plan never had"
                );
                assert!(
                    matches!(&plan_steps[*step], Step::CopyFile { .. }),
                    "the journal recorded a copy for step {step}, which is not a copy"
                );
                copied.insert(*step, fingerprint.clone());
            }
            Record::Renamed { to, .. } => renamed_to.push(norm(to)),
            _ => {}
        }
    }
    // A retarget's recorded `from` is the copy step's planned destination.
    for entry in &records {
        if let Record::Renamed { step, from, to } = &entry.record
            && let Some(dest) = actual_dest.get_mut(*step)
            && dest.as_deref() == Some(Path::new(from))
        {
            *dest = Some(PathBuf::from(to));
        }
    }

    // Every completion line names a file that is really there, content and all.
    for (step, fingerprint) in &copied {
        let dest = actual_dest[*step]
            .clone()
            .expect("a copy step has a destination");
        let actual = Fs::fingerprint(fake, &dest).unwrap_or_else(|error| {
            panic!("the journalled copy {} is gone: {error}", dest.display())
        });
        assert_eq!(
            ContentFingerprint(fingerprint.clone()),
            actual,
            "the journal reports {} complete but its content differs",
            dest.display()
        );
        assert!(
            !outcome
                .uncertain
                .iter()
                .any(|p| norm(&p.to_string_lossy()) == norm(&dest.to_string_lossy())),
            "{} is both journalled complete and reported uncertain",
            dest.display()
        );
    }

    // Conversely, every new regular file under the destination has a
    // completion line, or is a rename the journal recorded.
    let uncertain: Vec<String> = outcome
        .uncertain
        .iter()
        .map(|p| norm(&p.to_string_lossy()))
        .collect();
    let excluded: Vec<String> = pre_existing.iter().map(|p| norm(p)).collect();
    for info in fake.tree() {
        if info.is_dir || !under(&info.path, dest_root) {
            continue;
        }
        if excluded.contains(&norm(&info.path)) || uncertain.contains(&norm(&info.path)) {
            continue;
        }
        let described = copied.iter().any(|(step, fingerprint)| {
            actual_dest[*step]
                .as_deref()
                .map(|d| norm(&d.to_string_lossy()))
                == Some(norm(&info.path))
                && Fs::fingerprint(fake, Path::new(&info.path))
                    .map(|f| f.0 == *fingerprint)
                    .unwrap_or(false)
        }) || renamed_to.contains(&norm(&info.path));
        assert!(
            described,
            "{} sits in the destination with no completion line or rename describing it",
            info.path
        );
    }

    // A deletion is only ever described after its permission.
    for (index, entry) in records.iter().enumerate() {
        if let Record::SourceDeleted { step } = &entry.record {
            assert!(
                records[..index]
                    .iter()
                    .any(|earlier| matches!(&earlier.record,
                    Record::DeleteIntent { step: intent_step, .. } if intent_step == step)),
                "the source of step {step} was journalled deleted before its DeleteIntent"
            );
        }
    }

    // The journal's Done agrees with the outcome.
    if outcome.completed {
        assert!(
            !records
                .iter()
                .any(|entry| matches!(&entry.record, Record::Done { completed: false })),
            "the outcome reports completed but the journal ends Done:not-completed"
        );
    }

    // Uncertain files are journalled exactly as reported (enforced when the
    // engine writes the record at all).
    for entry in &records {
        if let Record::UncertainFile { path, .. } = &entry.record {
            assert!(
                uncertain.contains(&norm(path)),
                "the journal keeps {path} uncertain but the outcome does not list it"
            );
        }
    }

    // The job released every hold it took.
    assert_eq!(fake.holds_active(), 0, "the job left a file held");
}

/// No source is gone unless its copy was flushed and confirmed: a file still
/// there keeps its bytes; a file gone is proven by the journal (durable
/// `DeleteIntent`, verified copy matching on disk). Reads the journal fresh,
/// so after a crash only durable lines count.
fn assert_move_sources_accounted(
    fake: &mut FakeFs,
    before: &[fake::FakePathInfo],
    expected_contents: &BTreeMap<String, Vec<u8>>,
    journal_path: &Path,
    sources_root: &str,
    journal_failed: bool,
) {
    let records = journal_records(fake, journal_path);
    let mut copy_steps: BTreeMap<usize, (String, PathBuf)> = BTreeMap::new();
    let mut rename_steps: Vec<(String, PathBuf)> = Vec::new();
    if let Some(steps) = plan_of(&records) {
        for (index, step) in steps.iter().enumerate() {
            match step {
                Step::CopyFile {
                    source,
                    destination,
                    ..
                } => {
                    copy_steps.insert(
                        index,
                        (norm(&source.to_string_lossy()), destination.clone()),
                    );
                }
                Step::Rename { from, to, .. } => {
                    rename_steps.push((norm(&from.to_string_lossy()), to.clone()));
                }
                _ => {}
            }
        }
    }
    for expected in tree_under(before, sources_root) {
        if expected.is_dir {
            continue;
        }
        let path = expected.path.clone();
        let was = expected_contents
            .get(&norm(&path))
            .cloned()
            .unwrap_or_default();
        if let Some(now) = fake.contents(Path::new(&path)) {
            assert_eq!(now, was, "{path} changed in place");
            continue;
        }
        // Gone: its leaving must be proven and its content recoverable.
        if let Some((_, dest)) = rename_steps.iter().find(|(from, _)| *from == norm(&path)) {
            assert_eq!(
                fake.contents(Path::new(dest.as_os_str())),
                Some(was),
                "{path} was renamed away but its content is not at {}",
                dest.display()
            );
            // A journal failure can lose the completion record after the
            // rename happened; the tree changed truthfully and the plan
            // record still names the destination. Without a journal failure
            // the record must be there.
            assert!(
                journal_failed
                    || records.iter().any(|entry| matches!(&entry.record,
                        Record::Renamed { from, .. } if norm(from) == norm(&path))),
                "{path} vanished with no journalled rename"
            );
            continue;
        }
        let found = copy_steps
            .iter()
            .find(|(_, (source, _))| *source == norm(&path));
        let (step, (_, dest)) =
            found.unwrap_or_else(|| panic!("{path} vanished with no planned copy step"));
        let step = *step;
        let copied = records
            .iter()
            .find_map(|entry| match &entry.record {
                Record::Copied {
                    step: s,
                    fingerprint,
                    ..
                } if *s == step => Some(fingerprint.clone()),
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!("{path} is gone but no completion line for its copy survived")
            });
        let actual = Fs::fingerprint(fake, dest).unwrap_or_else(|error| {
            panic!("the verified copy {} is gone: {error}", dest.display())
        });
        assert_eq!(
            ContentFingerprint(copied),
            actual,
            "{path}'s copy does not match what was verified before its deletion"
        );
        let intent = records.iter().position(|entry| {
            matches!(&entry.record,
            Record::DeleteIntent { source, .. } if norm(source) == norm(&path))
        });
        assert!(
            intent.is_some(),
            "{path} was deleted without a journalled DeleteIntent"
        );
        if let Some(deleted) = records.iter().position(|entry| {
            matches!(&entry.record,
            Record::SourceDeleted { step: s }
            if copy_steps.get(s).map(|(source, _)| source.clone()) == Some(norm(&path)))
        }) {
            assert!(
                deleted > intent.expect("checked above"),
                "{path}'s deletion was journalled before its permission"
            );
        }
    }
}

/// Undo after any prefix restores the starting tree or says precisely what it
/// could not: everything left over is `Kept` with a reason; apart from
/// uncertain real-name leftovers (and folders kept only because they hold
/// one), the destination — and, for moves, the source — is exactly as it was.
fn assert_undo_restores_or_reports(
    fake: &mut FakeFs,
    before: &[fake::FakePathInfo],
    journal_path: &Path,
    uncertain: &[PathBuf],
    undo_journal: &Path,
    dest_root: &str,
    source_root: Option<&str>,
) {
    let uncertain: Vec<String> = uncertain
        .iter()
        .map(|p| norm(&p.to_string_lossy()))
        .collect();
    if journal_records(fake, journal_path).is_empty() {
        // No journal, no operation: the tree must be exactly as it started.
        assert_eq!(
            tree_without_journal(&fake.tree()),
            before,
            "without a journal the tree must be untouched"
        );
        return;
    }
    let undo_outcome = match undo::undo(fake, journal_path, undo_journal, t0()) {
        Ok(outcome) => outcome,
        Err(UndoError::NothingToUndo(_)) => {
            // Nothing the journal describes can be undone; only acceptable
            // when nothing was ever written.
            assert_eq!(
                tree_without_journal(&fake.tree()),
                before,
                "undo found nothing to do but the tree changed"
            );
            return;
        }
        Err(error) => panic!("undo failed: {error}"),
    };
    let after = fake.tree();
    // An uncertain file is exempt — and so is every folder kept only because
    // it holds one.
    let exempt = |path: &str| {
        uncertain.iter().any(|u| u == path) || uncertain.iter().any(|u| under(u, path) && u != path)
    };
    let before_dest: Vec<String> = tree_under(before, dest_root)
        .iter()
        .map(|info| norm(&info.path))
        .collect();
    for info in tree_under(&after, dest_root) {
        let path = norm(&info.path);
        if before_dest.contains(&path) || uncertain.contains(&path) {
            continue;
        }
        assert!(
            undo_outcome.kept.iter().any(|kept| matches!(kept,
                undo::ItemOutcome::Kept { path: kept_path, reason }
                if norm(&kept_path.to_string_lossy()) == path && !reason.is_empty())),
            "undo left {} with no kept-and-reported reason",
            info.path
        );
    }
    // Uncertain files (and a folder kept only for one) survive on both
    // sides: the destination returns to its start except for them.
    let surviving = |tree: &[fake::FakePathInfo]| -> Vec<fake::FakePathInfo> {
        tree.iter()
            .filter(|info| !exempt(&norm(&info.path)))
            .cloned()
            .collect()
    };
    let actual = surviving(&tree_under(&after, dest_root));
    let expected = surviving(&tree_under(before, dest_root));
    assert_eq!(
        actual,
        expected,
        "the destination did not return to its starting state after undo:\nactual={actual:?}\nexpected={expected:?}\nuncertain={uncertain:?}\nkept={kept:?}",
        kept = undo_outcome.kept
    );
    if let Some(root) = source_root {
        // A cross-volume move-back is a real copy: the restored files have
        // fresh identities by nature. Compare what the filesystem can keep:
        // structure, times, attributes and content.
        assert_eq!(
            without_identity(&tree_under(&after, root)),
            without_identity(&tree_under(before, root)),
            "the source tree did not return to its starting state after undo"
        );
    }
    assert_eq!(fake.holds_active(), 0, "undo left a hold behind");
}

/// After a crash, nothing journalled complete may have lost its bytes: every
/// durable `Copied` line matches the durable content at its destination (for
/// a move the copy is flushed and verified before its completion line can
/// become durable at the `DeleteIntent` boundary).
fn assert_crash_complete_copies_sound(fake: &mut FakeFs, journal_path: &Path) {
    let records = journal_records(fake, journal_path);
    let Some(plan_steps) = plan_of(&records) else {
        assert!(
            !records
                .iter()
                .any(|entry| matches!(&entry.record, Record::Copied { .. })),
            "a copy was journalled complete without a plan record"
        );
        return;
    };
    for entry in &records {
        if let Record::Copied {
            step, fingerprint, ..
        } = &entry.record
        {
            let Step::CopyFile { destination, .. } = &plan_steps[*step] else {
                panic!("the journal copied step {step}, which is not a copy");
            };
            let actual = Fs::fingerprint(fake, destination).unwrap_or_else(|error| {
                panic!(
                    "the journalled copy {} lost its content in the crash: {error}",
                    destination.display()
                )
            });
            assert_eq!(
                ContentFingerprint(fingerprint.clone()),
                actual,
                "{} collapsed in the crash but is still journalled complete",
                destination.display()
            );
        }
    }
}

// ---- happy paths (deterministic, exact comparisons) ----

#[test]
fn copy_file_happy_path() {
    let mut fake = fixture_copy();
    let probe_free_before = fake.volume_free("C:").expect("C: mounted");
    let before = fake.tree();
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("a plain copy succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.copied, 1);
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"alpha".to_vec());
    assert_eq!(
        tree_under(&fake.tree(), "C:/src"),
        tree_under(&before, "C:/src")
    );
    assert_eq!(
        fake.volume_free("C:"),
        Some(probe_free_before - 5),
        "free space dropped by the five copied bytes"
    );
    let records = journal_records(&mut fake, &journal(1));
    assert!(!records.is_empty());
    assert!(matches!(&records[0].record, Record::Header { kind } if *kind == OpKind::Copy));
    assert!(matches!(&records[1].record, Record::Plan { steps } if steps.len() == 1));
    assert!(records.iter().any(|entry| matches!(
        &entry.record,
        Record::Copied {
            step: 0,
            size: 5,
            ..
        }
    )));
    assert!(matches!(
        &records.last().expect("records").record,
        Record::Done { completed: true }
    ));
    assert_journal_describes_outcome(
        &mut fake,
        &journal(1),
        &outcome,
        OpKind::Copy,
        "C:/dst",
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn copy_folder_tree_happy_path() {
    let mut fake = fixture_copy();
    let before = fake.tree();
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/sub"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("a folder copy succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.copied, 2);
    assert_eq!(outcome.created_dirs, 2);
    assert_eq!(
        without_identity(&tree_under(&fake.tree(), "C:/dst/sub")),
        without_identity(&retarget_tree(
            &tree_under(&before, "C:/src/sub"),
            "C:/src/sub",
            "C:/dst/sub"
        )),
        "the subtree is copied once; the sibling empty/ folder is not"
    );
    assert_eq!(contents_at(&fake, "C:/dst/sub/s1.txt"), b"gamma".to_vec());
    assert_eq!(
        contents_at(&fake, "C:/dst/sub/deep/d1.txt"),
        b"delta".to_vec()
    );
    assert_eq!(
        info_of(&fake.tree(), "C:/dst/sub").times,
        info_of(&before, "C:/src/sub").times,
        "the folder's times were applied after its contents"
    );
    assert_eq!(
        info_of(&fake.tree(), "C:/dst/sub/deep").times,
        info_of(&before, "C:/src/sub/deep").times
    );
    assert_journal_describes_outcome(
        &mut fake,
        &journal(1),
        &outcome,
        OpKind::Copy,
        "C:/dst",
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn move_same_volume_happy() {
    let mut fake = fixture_move_same();
    let before = fake.tree();
    let identity = info_of(&before, "C:/src/f1.txt").identity;
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("a same-volume move succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.renamed, 1);
    assert_eq!(outcome.copied, 0);
    assert!(
        fake.contents(Path::new("C:/src/f1.txt")).is_none(),
        "the source name is gone"
    );
    let moved = info_of(&fake.tree(), "C:/dst/f1.txt");
    assert_eq!(
        moved.identity, identity,
        "a rename keeps the file's identity"
    );
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"alpha".to_vec());
    let records = journal_records(&mut fake, &journal(1));
    assert!(
        records
            .iter()
            .any(|entry| matches!(&entry.record, Record::Renamed { .. }))
    );
    assert!(
        !records
            .iter()
            .any(|entry| matches!(&entry.record, Record::Copied { .. })),
        "a same-volume move is not a copy"
    );
}

#[test]
fn move_folder_same_volume_happy() {
    let mut fake = fixture_move_same();
    let before = fake.tree();
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/sub"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("a folder move succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.renamed, 1);
    assert_eq!(outcome.copied, 0);
    assert_eq!(
        outcome.created_dirs, 0,
        "one rename carries the whole subtree"
    );
    assert_eq!(
        tree_under(&fake.tree(), "C:/dst/sub"),
        retarget_tree(
            &tree_under(&before, "C:/src/sub"),
            "C:/src/sub",
            "C:/dst/sub"
        ),
        "identities, times and structure travel with the rename"
    );
    assert_eq!(
        tree_under(&fake.tree(), "C:/src"),
        drop_under(&tree_under(&before, "C:/src"), "C:/src/sub")
    );
    assert!(
        !journal_records(&mut fake, &journal(1))
            .iter()
            .any(|entry| matches!(&entry.record, Record::Copied { .. }))
    );
}

#[test]
fn move_cross_volume_happy() {
    let mut fake = fixture_move_cross();
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/f2.txt"], "D:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("a cross-volume move succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.copied, 1);
    assert_eq!(outcome.deleted_sources, 1);
    assert!(
        fake.contents(Path::new("C:/src/f2.txt")).is_none(),
        "the source is gone"
    );
    assert_eq!(contents_at(&fake, "D:/dst/f2.txt"), b"beta".to_vec());
    assert_eq!(
        info_of(&fake.tree(), "D:/dst/f2.txt").stream_count,
        1,
        "the named stream travelled"
    );
    let records = journal_records(&mut fake, &journal(1));
    let copied = record_position(&records, |r| matches!(r, Record::Copied { step: 0, .. }))
        .expect("a Copied record");
    let verified = record_position(&records, |r| matches!(r, Record::Verified { step: 0 }))
        .expect("a Verified record");
    let intent = record_position(&records, |r| {
        matches!(r, Record::DeleteIntent { step: 1, .. })
    })
    .expect("a DeleteIntent record");
    let deleted = record_position(&records, |r| matches!(r, Record::SourceDeleted { step: 1 }))
        .expect("a SourceDeleted record");
    assert!(
        copied < verified && verified < intent && intent < deleted,
        "copy, verify, permission, deletion — in that order"
    );
    assert!(matches!(
        &records.last().expect("records").record,
        Record::Done { completed: true }
    ));
    assert_eq!(fake.holds_active(), 0);
    assert_journal_describes_outcome(
        &mut fake,
        &journal(1),
        &outcome,
        OpKind::Move,
        "D:/dst",
        &["D:/dst/sentinel.txt"],
    );
}

#[test]
fn case_only_rename() {
    let mut fake = fixture_move_same();
    let identity = info_of(&fake.tree(), "C:/src/f1.txt").identity;
    let outcome = do_run(
        &mut fake,
        &Request::Rename {
            path: PathBuf::from("C:/src/f1.txt"),
            new_name: "F1.TXT".to_string(),
        },
        &skip_decisions(),
        &journal(1),
    )
    .expect("a case-only rename succeeds");
    assert!(outcome.completed);
    assert_eq!(
        outcome.renamed, 2,
        "it goes through a unique intermediate name"
    );
    let renamed = info_of(&fake.tree(), "C:/src/F1.TXT");
    assert_eq!(renamed.identity, identity, "same entry, new case");
    // On an insensitive volume the old spelling still resolves to the same
    // entry; what changed is the entry's stored name.
    let tree = fake.tree();
    let stored = tree
        .iter()
        .find(|info| info.identity == identity)
        .expect("the renamed entry exists");
    assert!(
        stored.path.ends_with("F1.TXT"),
        "the entry's stored name carries the new case, got {}",
        stored.path
    );
    let count = journal_records(&mut fake, &journal(1))
        .iter()
        .filter(|entry| matches!(&entry.record, Record::Renamed { .. }))
        .count();
    assert_eq!(count, 2, "both rename steps are journalled");
}

#[test]
fn case_only_rename_on_sensitive_volume() {
    // Review §4 row 17, second half: a case-sensitive folder needs no
    // intermediate name — F1.TXT is simply a new name.
    let mut fake = fixture_move_same();
    fake.mount(
        "S:",
        VolumeCaps {
            case_sensitive_dirs: true,
            ..NTFS
        },
        1_000_000_000,
    );
    fake.create_dir("S:/src");
    fake.write_file("S:/src/Photo.jpg", b"picture".to_vec());
    let outcome = do_run(
        &mut fake,
        &Request::Rename {
            path: PathBuf::from("S:/src/Photo.jpg"),
            new_name: "photo.jpg".to_string(),
        },
        &skip_decisions(),
        &journal(1),
    )
    .expect("the rename succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.renamed, 1, "one step, no intermediate");
    assert_eq!(contents_at(&fake, "S:/src/photo.jpg"), b"picture".to_vec());
    assert!(fake.contents(Path::new("S:/src/Photo.jpg")).is_none());
}

#[test]
fn new_folder_and_undo() {
    let mut fake = fixture_copy();
    let request = Request::NewFolder {
        parent: PathBuf::from("C:/dst"),
        name: "newdir".to_string(),
    };
    let outcome =
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("a new folder succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.created_dirs, 1);
    assert!(info_of(&fake.tree(), "C:/dst/newdir").is_dir);
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert_eq!(undo_outcome.restored, 1);
    assert!(
        fake.tree()
            .iter()
            .all(|info| norm(&info.path) != "C:/dst/newdir"),
        "the created folder is gone after undo"
    );
}

#[test]
fn new_folder_undo_kept_when_not_empty() {
    let mut fake = fixture_copy();
    let request = Request::NewFolder {
        parent: PathBuf::from("C:/dst"),
        name: "newdir".to_string(),
    };
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("a new folder succeeds");
    fake.write_file("C:/dst/newdir/x.txt", b"z".to_vec());
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert!(
        undo_outcome.kept.iter().any(|kept| matches!(kept,
            undo::ItemOutcome::Kept { path, reason }
            if norm(&path.to_string_lossy()) == "C:/dst/newdir" && reason.contains("not empty"))),
        "kept: {:?}",
        undo_outcome.kept
    );
    assert!(
        info_of(&fake.tree(), "C:/dst/newdir").is_dir,
        "the folder survives"
    );
    assert_eq!(contents_at(&fake, "C:/dst/newdir/x.txt"), b"z".to_vec());
}

#[test]
fn streams_ntfs_copy_kept() {
    let mut fake = fixture_copy();
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/f2.txt"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the copy succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.copied, 1);
    assert_eq!(
        info_of(&fake.tree(), "C:/dst/f2.txt").stream_count,
        1,
        "the named stream travelled"
    );
    assert_eq!(info_of(&fake.tree(), "C:/src/f2.txt").stream_count, 1);
    assert_journal_describes_outcome(
        &mut fake,
        &journal(1),
        &outcome,
        OpKind::Copy,
        "C:/dst",
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn undo_reports_changed_copy() {
    let mut fake = fixture_copy();
    do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the copy succeeds");
    fake.overwrite_file("C:/dst/f1.txt", b"changed".to_vec());
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert!(
        undo_outcome.kept.iter().any(|kept| matches!(kept,
            undo::ItemOutcome::Kept { path, reason }
            if norm(&path.to_string_lossy()) == "C:/dst/f1.txt"
                && (reason.contains("changed") || reason.contains("different")))),
        "kept: {:?}",
        undo_outcome.kept
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/f1.txt"),
        b"changed".to_vec(),
        "the edit survives"
    );
    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha".to_vec());
}

#[test]
fn undo_reports_taken_old_name() {
    let mut fake = fixture_move_same();
    let identity = info_of(&fake.tree(), "C:/src/f1.txt").identity;
    do_run(
        &mut fake,
        &Request::Rename {
            path: PathBuf::from("C:/src/f1.txt"),
            new_name: "renamed.txt".to_string(),
        },
        &skip_decisions(),
        &journal(1),
    )
    .expect("the rename succeeds");
    fake.write_file("C:/src/f1.txt", b"occupied".to_vec());
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert!(
        undo_outcome.kept.iter().any(|kept| matches!(kept,
            undo::ItemOutcome::Kept { reason, .. } if reason.contains("taken"))),
        "kept: {:?}",
        undo_outcome.kept
    );
    assert_eq!(
        contents_at(&fake, "C:/src/f1.txt"),
        b"occupied".to_vec(),
        "the occupant survives"
    );
    let tree = fake.tree();
    let survivor = tree
        .iter()
        .find(|info| !info.is_dir && info.identity == identity)
        .expect("the renamed entry still exists somewhere");
    assert!(
        under(&survivor.path, "C:/src"),
        "the entry was not lost, at whatever name"
    );
    assert_eq!(contents_at(&fake, &survivor.path), b"alpha".to_vec());
}

#[test]
fn folder_into_itself_refused() {
    let mut fake = fixture_copy();
    let before = tree_without_journal(&fake.tree());
    let mut engine = Engine::new(&mut fake);
    // The pinned planner refuses inside-source destinations by listing them in
    // the plan, not by failing it.
    let plan = engine
        .plan(&copy_req(&["C:/src/sub"], "C:/src/sub/deep"))
        .expect("planning only reads");
    assert_eq!(plan.refused.len(), 1, "the inside-source source is listed");
    assert_eq!(plan.refused[0].refusal, Refusal::DestinationInsideSource);
    assert!(
        plan.steps.is_empty(),
        "nothing is planned against the source's own subtree"
    );
    let outcome = engine
        .execute(
            &plan,
            &Decisions::default(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("running a refused plan writes nothing");
    assert_eq!(outcome.copied + outcome.renamed + outcome.created_dirs, 0);
    assert_eq!(
        tree_without_journal(&fake.tree()),
        before,
        "nothing was created in the source"
    );
    assert_eq!(fake.holds_active(), 0);
}

#[test]
fn overlapping_selection_pruned() {
    let mut fake = fixture_copy();
    let before = fake.tree();
    let decisions = skip_decisions();
    let mut engine = Engine::new(&mut fake);
    let plan = engine
        .plan(&copy_req(&["C:/src/sub", "C:/src/sub/deep"], "C:/dst"))
        .expect("the plan builds");
    assert_eq!(
        plan.refused.len(),
        1,
        "the nested source is listed, not silently doubled"
    );
    assert_eq!(
        plan.refused[0].refusal,
        Refusal::CoveredBySelectedParent {
            parent: PathBuf::from("C:/src/sub")
        }
    );
    let outcome = engine
        .execute(&plan, &decisions, &journal(1), t0(), &mut run::RunAll)
        .expect("the run succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.copied, 2);
    assert_eq!(outcome.created_dirs, 2);
    assert_eq!(
        without_identity(&tree_under(&fake.tree(), "C:/dst/sub")),
        without_identity(&retarget_tree(
            &tree_under(&before, "C:/src/sub"),
            "C:/src/sub",
            "C:/dst/sub"
        )),
        "the nested source is copied exactly once, through its parent"
    );
    assert_journal_describes_outcome(
        &mut fake,
        &journal(1),
        &outcome,
        OpKind::Copy,
        "C:/dst",
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn streams_fat32_move_refused() {
    let mut fake = fixture_fat();
    let before_e = tree_under(&fake.tree(), "E:");
    let mut engine = Engine::new(&mut fake);
    let plan = engine
        .plan(&move_req(&["C:/src/f2.txt"], "E:/dst"))
        .expect("the plan builds");
    assert_eq!(plan.refused.len(), 1);
    assert_eq!(plan.refused[0].refusal, Refusal::StreamsNotStorable);
    assert!(
        plan.steps.is_empty(),
        "a move that would lose streams does not run"
    );
    let outcome = engine
        .execute(
            &plan,
            &Decisions::default(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("nothing was written");
    assert_eq!(outcome.copied, 0);
    assert_eq!(
        tree_under(&fake.tree(), "E:"),
        before_e,
        "the destination is untouched"
    );
    assert_eq!(
        info_of(&fake.tree(), "C:/src/f2.txt").stream_count,
        1,
        "the source keeps its stream"
    );
}

#[test]
fn streams_fat32_copy_drops_and_reports_the_loss() {
    // PLAN §5.4: a copy to a volume that cannot hold alternate streams
    // proceeds, but the loss is listed (plan.losses), never silent.
    let mut fake = fixture_fat();
    let mut engine = Engine::new(&mut fake);
    let plan = engine
        .plan(&copy_req(&["C:/src/f2.txt"], "E:/dst"))
        .expect("the plan builds");
    assert!(
        plan.losses
            .iter()
            .any(|loss| norm(&loss.path.to_string_lossy()) == "C:/src/f2.txt"
                && loss.reason.to_lowercase().contains("stream")),
        "the stream loss is listed: {:?}",
        plan.losses
    );
    let outcome = engine
        .execute(
            &plan,
            &Decisions::default(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("the copy succeeds");
    assert_eq!(outcome.copied, 1);
    assert_eq!(contents_at(&fake, "E:/dst/f2.txt"), b"beta".to_vec());
    assert_eq!(
        info_of(&fake.tree(), "E:/dst/f2.txt").stream_count,
        0,
        "FAT32 cannot hold the stream"
    );
    assert_eq!(info_of(&fake.tree(), "C:/src/f2.txt").stream_count, 1);
}

#[test]
fn encrypted_refused_on_fat32() {
    let mut fake = fixture_fat();
    fake.write_file("C:/src/enc.txt", b"secret".to_vec());
    fake.set_attrs("C:/src/enc.txt", Attrs::ENCRYPTED);
    let before = tree_without_journal(&fake.tree());
    for (n, kind) in [(1usize, OpKind::Copy), (2usize, OpKind::Move)] {
        let request = match kind {
            OpKind::Copy => copy_req(&["C:/src/enc.txt"], "E:/dst"),
            _ => move_req(&["C:/src/enc.txt"], "E:/dst"),
        };
        let mut engine = Engine::new(&mut fake);
        let plan = engine.plan(&request).expect("the plan builds");
        assert_eq!(
            plan.refused.len(),
            1,
            "{kind:?}: the encrypted file is listed"
        );
        assert_eq!(plan.refused[0].refusal, Refusal::EncryptionNotStorable);
        assert!(plan.steps.is_empty(), "{kind:?}: nothing runs against it");
        let outcome = engine
            .execute(
                &plan,
                &Decisions::default(),
                &journal(n),
                t0(),
                &mut run::RunAll,
            )
            .expect("nothing was written");
        assert_eq!(
            outcome.copied + outcome.renamed,
            0,
            "{kind:?}: nothing moved"
        );
    }
    assert_eq!(
        tree_without_journal(&fake.tree()),
        before,
        "the source kept its encrypted original through both refusals"
    );
}

#[test]
fn placeholder_refused() {
    let mut fake = fixture_copy();
    fake.write_file("C:/src/cloud.txt", b"remote".to_vec());
    fake.set_reparse("C:/src/cloud.txt", Reparse::Placeholder);
    fake.write_file("C:/src/attrcloud.txt", b"remote too".to_vec());
    fake.set_attrs("C:/src/attrcloud.txt", Attrs::PLACEHOLDER);
    let before = tree_without_journal(&fake.tree());
    let mut engine = Engine::new(&mut fake);
    let plan = engine
        .plan(&copy_req(
            &["C:/src/cloud.txt", "C:/src/attrcloud.txt"],
            "C:/dst",
        ))
        .expect("the plan builds");
    assert_eq!(plan.refused.len(), 2, "both placeholders are listed");
    assert!(
        plan.refused
            .iter()
            .all(|item| item.refusal == Refusal::PlaceholderNeverDownloaded)
    );
    assert!(plan.steps.is_empty(), "placeholders are never downloaded");
    let outcome = engine
        .execute(
            &plan,
            &Decisions::default(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("nothing was written");
    assert_eq!(outcome.copied, 0);
    assert_eq!(
        tree_without_journal(&fake.tree()),
        before,
        "the placeholders were never downloaded or removed"
    );
}

#[test]
fn identity_unknown_refused() {
    // The pinned planner refuses destructive steps when the *source's*
    // identity is unknown, so the fixture keeps a file on the opaque share.
    let mut fake = fixture_opaque();
    let before = tree_without_journal(&fake.tree());
    for (n, kind) in [(1usize, OpKind::Copy), (2usize, OpKind::Move)] {
        let request = match kind {
            OpKind::Copy => copy_req(&["N:/remote.txt"], "N:/dst"),
            _ => move_req(&["N:/remote.txt"], "N:/dst"),
        };
        let mut engine = Engine::new(&mut fake);
        let plan = engine.plan(&request).expect("planning only reads");
        assert_eq!(
            plan.refused.len(),
            1,
            "{kind:?}: the opaque-source item is listed"
        );
        assert_eq!(plan.refused[0].refusal, Refusal::IdentityUnknownDestructive);
        assert!(plan.steps.is_empty(), "{kind:?}: nothing runs against it");
        let outcome = engine
            .execute(
                &plan,
                &Decisions::default(),
                &journal(n),
                t0(),
                &mut run::RunAll,
            )
            .expect("nothing was written");
        assert_eq!(
            outcome.copied + outcome.renamed,
            0,
            "{kind:?}: nothing moved"
        );
    }
    assert_eq!(
        tree_without_journal(&fake.tree()),
        before,
        "nothing was written to the opaque share"
    );
    assert_eq!(fake.holds_active(), 0);
}

#[test]
fn not_enough_space_is_refused_in_planning() {
    let mut fake = fixture_fat_free(4);
    let mut engine = Engine::new(&mut fake);
    let error = engine
        .plan(&copy_req(&["C:/src/f1.txt"], "E:/dst"))
        .expect_err("five bytes do not fit in four");
    assert_eq!(error, PlanError::NotEnoughSpace { needed: 5, free: 4 });
    assert!(
        fake.tree()
            .iter()
            .all(|info| norm(&info.path) == "E:/dst" || !under(&info.path, "E:/dst")),
        "nothing was written"
    );
}

#[test]
fn name_too_long_refused() {
    let mut fake = fixture_move_same();
    let mut engine = Engine::new(&mut fake);
    let error = engine
        .plan(&Request::Rename {
            path: PathBuf::from("C:/src/f1.txt"),
            new_name: "x".repeat(300),
        })
        .expect_err("a 300-character name is refused");
    assert!(matches!(error, PlanError::NameTooLong(_)), "got {error:?}");
}

#[test]
fn keep_both_suffix_and_undo() {
    let mut fake = fixture_copy();
    fake.write_file("C:/dst/f1.txt", b"original".to_vec());
    let before = tree_without_journal(&fake.tree());
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &choice_decisions(ConflictChoice::KeepBoth),
        &journal(1),
    )
    .expect("the keep-both copy succeeds");
    assert!(outcome.completed);
    assert_eq!(outcome.copied, 1);
    assert_eq!(
        contents_at(&fake, "C:/dst/f1 (2).txt"),
        b"alpha".to_vec(),
        "the copy sits beside the original under a suffixed name"
    );
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"original".to_vec());
    assert_journal_describes_outcome(
        &mut fake,
        &journal(1),
        &outcome,
        OpKind::Copy,
        "C:/dst",
        &["C:/dst/sentinel.txt", "C:/dst/f1.txt"],
    );
    assert_undo_restores_or_reports(
        &mut fake,
        &before,
        &journal(1),
        &[],
        &journal(2),
        "C:/dst",
        None,
    );
    assert!(
        fake.tree()
            .iter()
            .all(|info| norm(&info.path) != "C:/dst/f1 (2).txt"),
        "undo removed the (2) copy"
    );
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"original".to_vec());
}

#[test]
fn skip_decision_keeps_everything() {
    let mut fake = fixture_copy();
    fake.write_file("C:/dst/f1.txt", b"original".to_vec());
    let before = tree_without_journal(&fake.tree());
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &choice_decisions(ConflictChoice::Skip),
        &journal(1),
    )
    .expect("a skipped item is not an error");
    assert!(
        !outcome.completed,
        "a skipped item means not everything finished"
    );
    assert!(!outcome.skipped.is_empty(), "the skip is reported");
    assert_eq!(
        tree_without_journal(&fake.tree()),
        before,
        "nothing was written"
    );
    assert_eq!(fake.holds_active(), 0);
}

#[test]
fn replace_decision_is_refused() {
    let mut fake = fixture_copy();
    fake.write_file("C:/dst/f1.txt", b"original".to_vec());
    let before = tree_without_journal(&fake.tree());
    let error = do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &choice_decisions(ConflictChoice::Replace),
        &journal(1),
    )
    .expect_err("replace needs the later M3 flow");
    assert!(
        matches!(error, RunError::ReplaceUnsupported(_)),
        "got {error:?}"
    );
    assert_eq!(
        tree_without_journal(&fake.tree()),
        before,
        "nothing changed"
    );
    assert_eq!(fake.holds_active(), 0);
}

#[test]
fn cancel_reports_and_restores() {
    // Review §4 row 24: cancel at start, between the files and past the end.
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "C:/dst");
    let decisions = skip_decisions();
    for k in 1..=8 {
        let mut fake = fixture_copy();
        let before = tree_without_journal(&fake.tree());
        let outcome = {
            let mut engine = Engine::new(&mut fake);
            engine
                .execute_request(
                    &request,
                    &decisions,
                    &journal(1),
                    t0(),
                    &mut CancelAfter { from: k, seen: 0 },
                )
                .expect("a cancelled run is not an error")
        };
        if outcome.cancelled {
            assert!(
                journal_records(&mut fake, &journal(1))
                    .iter()
                    .any(|entry| matches!(&entry.record, Record::Done { completed: false })),
                "cancel k={k}: the journal ends Done:not-completed"
            );
            if outcome.copied == 1 {
                // Cancelled exactly between the two files.
                assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"alpha".to_vec());
                assert!(
                    fake.contents(Path::new("C:/dst/f2.txt")).is_none(),
                    "cancel k={k}: the second file never appeared"
                );
            }
            assert_journal_describes_outcome(
                &mut fake,
                &journal(1),
                &outcome,
                OpKind::Copy,
                "C:/dst",
                &["C:/dst/sentinel.txt"],
            );
            assert_undo_restores_or_reports(
                &mut fake,
                &before,
                &journal(1),
                &outcome.uncertain,
                &journal(2),
                "C:/dst",
                None,
            );
        } else {
            // k landed past the last flow call: the job ran to the end.
            assert!(
                outcome.completed,
                "cancel k={k}: without a cancel the job completes"
            );
        }
        assert_eq!(fake.holds_active(), 0, "cancel k={k}: holds released");
    }
}

#[test]
fn torn_journal_still_undoes_precisely() {
    let mut fake = fixture_move_cross();
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/f2.txt"], "D:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the happy move succeeds");
    assert!(outcome.completed);
    fake.crash();
    fake.crash_torn_journal();
    let entries = read_journal(&mut fake, &journal(1)).expect("the torn journal still reads");
    assert!(
        entries.len() >= 2,
        "the header and plan survive a torn tail"
    );
    assert!(matches!(&entries[0].record, Record::Header { kind } if *kind == OpKind::Move));
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0())
        .expect("undo runs on the torn journal");
    assert_eq!(undo_outcome.restored, 1);
    assert_eq!(
        contents_at(&fake, "C:/src/f2.txt"),
        b"beta".to_vec(),
        "the source is back"
    );
    assert!(
        fake.contents(Path::new("D:/dst/f2.txt")).is_none(),
        "the copy went back"
    );
    // Review §4 row 33, undo half: undoing twice changes nothing more.
    // The second undo runs as a fresh process would: the first undo's
    // journal closed with it.
    fake.close_journal("J:/ops/2.journal");
    let after_first = tree_without_journal(&fake.tree());
    let second =
        undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("the second undo runs");
    assert_eq!(
        tree_without_journal(&fake.tree()),
        after_first,
        "the second undo changed nothing"
    );
    assert!(
        second.kept.iter().any(|kept| matches!(kept,
            undo::ItemOutcome::Kept { reason, .. } if !reason.is_empty())),
        "the second undo says what it could not: {:?}",
        second.kept
    );
}

// ---- the sweeps (acceptance gate 1: fail every call in sequence) ----

#[allow(clippy::too_many_arguments)]
fn fail_sweep(
    name: &str,
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    kind: OpKind,
    dest_root: &str,
    source_root: Option<&str>,
    atomic: bool,
    pre_existing: &[&str],
) {
    // The uninterrupted run fixes the call count and the finished tree.
    let mut probe = fixture();
    let clean = do_run(&mut probe, request, decisions, &journal(1))
        .unwrap_or_else(|error| panic!("{name}: the clean run must succeed, got {error:?}"));
    assert!(clean.completed, "{name}: the clean run must complete");
    let total_calls = probe.calls();
    let after_tree = tree_without_journal(&probe.tree());

    for n in 1..=total_calls + 2 {
        let context = format!("{name} n={n}");
        let mut fake = fixture();
        let before = tree_without_journal(&fake.tree());
        let source_contents = source_root.map(|root| contents_under(&fake, root));
        fake.fail_at(n);
        let result = do_run(&mut fake, request, decisions, &journal(1));
        fake.disarm();
        match result {
            Ok(outcome) => {
                if atomic {
                    let current = tree_without_journal(&fake.tree());
                    assert!(
                        current == before || current == after_tree,
                        "{context}: only the before or after tree is possible, got\n{current:?}"
                    );
                }
                let journal_failed = outcome
                    .failed
                    .iter()
                    .any(|failed| failed.reason.starts_with("journal:"));
                match source_root {
                    Some(root) => {
                        let expected = source_contents
                            .as_ref()
                            .expect("source contents were captured");
                        assert_move_sources_accounted(
                            &mut fake,
                            &before,
                            expected,
                            &journal(1),
                            root,
                            journal_failed,
                        );
                    }
                    None => assert_sources_intact(&fake, &before, "C:/src"),
                }
                assert_journal_describes_outcome(
                    &mut fake,
                    &journal(1),
                    &outcome,
                    kind,
                    dest_root,
                    pre_existing,
                );
                assert_undo_restores_or_reports(
                    &mut fake,
                    &before,
                    &journal(1),
                    &outcome.uncertain,
                    &journal(2),
                    dest_root,
                    source_root,
                );
            }
            Err(RunError::Journal(_)) => {
                // Destructive work stopped at the journal failure. Whatever
                // source is gone was fully journalled with its verified copy
                // on disk; an atomic op shows only the before or after tree.
                if atomic {
                    let current = tree_without_journal(&fake.tree());
                    assert!(
                        current == before || current == after_tree,
                        "{context}: only the before or after tree is possible, got\n{current:?}"
                    );
                }
                match source_root {
                    Some(root) => {
                        let expected = source_contents
                            .as_ref()
                            .expect("source contents were captured");
                        assert_move_sources_accounted(
                            &mut fake,
                            &before,
                            expected,
                            &journal(1),
                            root,
                            true,
                        );
                    }
                    None => assert_sources_intact(&fake, &before, "C:/src"),
                }
                // Holds are deliberately not asserted here: the runner may
                // return early on a journal failure before releasing them.
            }
            Err(RunError::Plan(_)) => {
                // The injected fault landed in planning itself: nothing was
                // written, no journal exists, and the tree is exactly as it
                // started.
                let current = tree_without_journal(&fake.tree());
                assert!(
                    current == before,
                    "{context}: a planning failure must leave the tree untouched, got\n{current:?}"
                );
                assert!(
                    journal_records(&mut fake, &journal(1)).is_empty(),
                    "{context}: a planning failure must not leave a journal",
                );
            }
            Err(error) => panic!("{context}: unexpected run error {error:?}"),
        }
    }
}

#[test]
fn sweep_copy_file() {
    fail_sweep(
        "copy_file",
        fixture_copy,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        OpKind::Copy,
        "C:/dst",
        None,
        false,
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn sweep_copy_folder() {
    fail_sweep(
        "copy_folder",
        fixture_copy,
        &copy_req(&["C:/src/sub"], "C:/dst"),
        &skip_decisions(),
        OpKind::Copy,
        "C:/dst",
        None,
        false,
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn sweep_move_cross_volume() {
    fail_sweep(
        "move_cross_volume",
        fixture_move_cross,
        &move_req(&["C:/src/f2.txt"], "D:/dst"),
        &skip_decisions(),
        OpKind::Move,
        "D:/dst",
        Some("C:/src"),
        false,
        &["D:/dst/sentinel.txt"],
    );
}

#[test]
fn sweep_move_same_volume() {
    fail_sweep(
        "move_same_volume",
        fixture_move_same,
        &move_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        OpKind::Move,
        "C:/dst",
        Some("C:/src"),
        true,
        &[],
    );
}

#[test]
fn sweep_new_folder() {
    fail_sweep(
        "new_folder",
        fixture_copy,
        &Request::NewFolder {
            parent: PathBuf::from("C:/dst"),
            name: "newdir".to_string(),
        },
        &skip_decisions(),
        OpKind::NewFolder,
        "C:/dst",
        None,
        true,
        &["C:/dst/sentinel.txt"],
    );
}

#[test]
fn sweep_crash_move_cross_volume() {
    // Like the cross-volume fail sweep, but the n-th call *succeeds* and then
    // the power goes. A crashed process does not undo; instead the durable
    // journal must prove every disappearance (a flushed DeleteIntent before
    // any deletion, read fresh through the crashed fake) and no copy may be
    // journalled complete whose bytes collapsed.
    let name = "crash_move_cross_volume";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let mut probe = fixture_move_cross();
    let clean = do_run(&mut probe, &request, &decisions, &journal(1))
        .unwrap_or_else(|error| panic!("{name}: the clean run must succeed, got {error:?}"));
    assert!(clean.completed, "{name}: the clean run must complete");
    let total_calls = probe.calls();

    for n in 1..=total_calls + 2 {
        let mut fake = fixture_move_cross();
        let before = fake.tree();
        let expected = contents_under(&fake, "C:/src");
        fake.crash_at(n);
        let _outcome = do_run(&mut fake, &request, &decisions, &journal(1));
        assert_move_sources_accounted(&mut fake, &before, &expected, &journal(1), "C:/src", true);
        assert_crash_complete_copies_sound(&mut fake, &journal(1));
        assert_eq!(
            fake.holds_active(),
            0,
            "{name} n={n}: the crash released every hold"
        );
    }
}
