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
//!    conflict dialog is open) is pinned here with a fresh folder in its place
//!    (`mutations.rs`); the exchange for a real junction is tested in
//!    `mdfile_win::ops::fault`.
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
//! 10. The `Outcome` a crashed run returns is not asserted, because no caller would
//!     ever see it; the durable journal and the tree are.
//! 11. In the fail sweeps an uncertain real-name file is exempt from the undo check.
//!     `interrupted.rs` checks it: undo removes such a file or names it.
//! 12. Acceptance 8's "tear each record" is approximated by one torn tail.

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
    // What a content comparison cannot see travels through every sweep too.
    fake.set_attrs("C:/src/sub", Attrs::HIDDEN);
    fake.set_attrs("C:/src/sub/deep", Attrs::READONLY);
    fake.set_attrs("C:/src/sub/s1.txt", Attrs::READONLY);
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

/// A copy whose destination name is already taken, for the keep-both sweeps.
fn fixture_keep_both() -> FakeFs {
    let mut fake = fixture_copy();
    fake.write_file("C:/dst/f1.txt", b"original".to_vec());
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

/// A share that gives files no identity.
fn fixture_opaque() -> FakeFs {
    fixture_without_identities(OPAQUE_SHARE)
}

/// A FAT32 stick: no identities either, and no named streams.
fn fixture_fat_stick() -> FakeFs {
    fixture_without_identities(FAT32)
}

fn fixture_without_identities(caps: VolumeCaps) -> FakeFs {
    let mut fake = FakeFs::new();
    fake.mount("C:", NTFS, 1_000_000_000);
    fake.mount("N:", caps, 1_000_000_000);
    fake.mount("J:", NTFS, 1_000_000);
    seed_source(&mut fake);
    fake.create_dir("N:/dst");
    fake.write_file("N:/remote.txt", b"far".to_vec());
    fake.write_file("N:/pack/inner/deep.txt", b"deep".to_vec());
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

/// The tree with every date the operation's own work left (a folder's modified date
/// moves when something in it comes or goes) reduced to "during the operation". When
/// exactly depends on how many calls ran; which entries carry such a date does not.
fn settled(tree: &[fake::FakePathInfo]) -> Vec<fake::FakePathInfo> {
    let settle = |date: i64| date.min(fake::CLOCK_START);
    tree.iter()
        .map(|info| {
            let mut info = info.clone();
            info.times.created = settle(info.times.created);
            info.times.modified = settle(info.times.modified);
            info
        })
        .collect()
}

/// The tree with the modified dates of folders that stay throughout set aside: work
/// inside them moves those and nothing brings them back. `restored` are the folders
/// the operation was to remove, whose dates an undo owes.
fn without_working_dates(
    tree: &[fake::FakePathInfo],
    restored: &[String],
) -> Vec<fake::FakePathInfo> {
    tree.iter()
        .map(|info| {
            let mut info = info.clone();
            if info.is_dir && !restored.contains(&norm(&info.path)) {
                info.times.modified = fake::CLOCK_START;
            }
            info
        })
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

/// Whether an interrupted run left a file or folder whose origin nothing can prove:
/// something other than its source's whole content stands at a planned name, and the
/// journal never got to say that mdfile began it. Only then may recovery ask. A name that
/// was taken before a step's turn, by the owner or by an earlier step, puts nothing of that
/// step in doubt. Read
/// from the journal and the disk, not from what recovery says.
fn left_unproven(fake: &mut FakeFs, journal_path: &Path) -> bool {
    let records = journal_records(fake, journal_path);
    let Some(mut steps) = plan_of(&records) else {
        return false;
    };
    let mut accounted = std::collections::BTreeSet::new();
    let mut new_folder = false;
    let mut taken = std::collections::BTreeSet::new();
    for entry in &records {
        match &entry.record {
            Record::NameTaken { path, .. } => {
                taken.insert(PathBuf::from(path));
            }
            Record::Header { kind } => new_folder = *kind == OpKind::NewFolder,
            Record::Retargeted { step, from, to } => {
                plan::retarget_from(steps.iter_mut().skip(*step), Path::new(from), Path::new(to));
            }
            Record::DestIdentity { step, .. }
            | Record::FolderCreated { step, .. }
            | Record::LeftOut {
                step: Some(step), ..
            } => {
                accounted.insert(*step);
            }
            _ => {}
        }
    }
    steps.iter().enumerate().any(|(index, step)| {
        !accounted.contains(&index)
            && match step {
                Step::CopyFile {
                    source,
                    destination,
                    ..
                } => {
                    !taken.contains(destination)
                        && !steps[..index].iter().any(|earlier| {
                            matches!(earlier, Step::CopyFile { destination: name, .. } if name == destination)
                        })
                        && fake
                            .contents(destination)
                            .is_some_and(|found| fake.contents(source) != Some(found))
                }
                Step::CreateDir { path, .. } => {
                    new_folder && fake.tree().iter().any(|info| Path::new(&info.path) == path)
                }
                _ => false,
            }
    })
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
    journal_failed: bool,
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
    let plan_steps: Vec<Step> =
        match records[1..]
            .iter()
            .map(|entry| &entry.record)
            .find(|record| {
                !matches!(
                    record,
                    Record::LeftOut { step: None, .. }
                        | Record::Lost { .. }
                        | Record::NameTaken { .. }
                        | Record::KeepsBoth
                        | Record::Answered { .. }
                )
            }) {
            Some(Record::Plan { steps }) => steps.clone(),
            other => panic!(
                "the plan must come before anything but what the run leaves out, got {other:?}"
            ),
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
    // The sequence number of each Copied record, so the uncertainty check
    // can tell a durable completion from one a failed flush left pending.
    let mut copied_seqs: BTreeMap<usize, u64> = BTreeMap::new();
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
                copied_seqs.insert(*step, entry.seq);
            }
            Record::Renamed { to, .. } => renamed_to.push(norm(to)),
            _ => {}
        }
    }
    // A retarget's recorded `from` is the step's planned destination
    // (run.rs's convention; the record kind is Retargeted).
    for entry in &records {
        if let Record::Retargeted { step, from, to } = &entry.record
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
        if journal_failed {
            // The flush died around this record: the copy may be reported
            // uncertain even though its record survived in the writer's
            // buffer (the run's own drain already moved it there).
            continue;
        }
        // A copy whose completion record is DURABLE may not also be
        // reported uncertain. A record left PENDING by a failed flush is
        // the honest middle state: the copy is complete as cached data, and
        // the engine cannot prove the record durable, so it reports
        // uncertain — both at once is correct there.
        let durable_lines = fake.journal_durable_line_count(journal_path);
        let record_is_pending = copied_seqs
            .get(step)
            .is_some_and(|seq| *seq > durable_lines as u64);
        assert!(
            record_is_pending
                || !outcome
                    .uncertain
                    .iter()
                    .any(|p| norm(&p.to_string_lossy()) == norm(&dest.to_string_lossy())),
            "{} is both journalled complete-and-durable and reported uncertain",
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
            journal_failed || described,
            "uncertain={uncertain:?} copied_steps={copied_steps:?} outcome={outcome:?}: {offender} sits in the destination with no completion line or rename describing it",
            copied_steps = copied.keys().collect::<Vec<_>>(),
            offender = info.path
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
    if let Some(mut steps) = plan_of(&records) {
        for entry in &records {
            if let Record::Retargeted { step, from, to } = &entry.record {
                plan::retarget_from(steps.iter_mut().skip(*step), Path::new(from), Path::new(to));
            }
        }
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
    let removed: Vec<String> = plan_of(&journal_records(fake, journal_path))
        .unwrap_or_default()
        .iter()
        .filter_map(|step| match step {
            Step::RemoveDirIfEmpty { path, .. } => Some(norm(&path.to_string_lossy())),
            _ => None,
        })
        .collect();
    let actual = without_working_dates(&surviving(&tree_under(&after, dest_root)), &removed);
    let expected = without_working_dates(&surviving(&tree_under(before, dest_root)), &removed);
    assert_eq!(
        actual,
        expected,
        "the destination did not return to its starting state after undo:\nactual={actual:?}\nexpected={expected:?}\nuncertain={uncertain:?}\nkept={kept:?}",
        kept = undo_outcome.kept
    );
    if let Some(root) = source_root {
        // A cross-volume move-back is a real copy, so the restored files and
        // folders have fresh identities by nature. Everything else is as it was:
        // structure, attributes, times and content, folders included.
        assert_eq!(
            without_identity(&without_working_dates(&tree_under(&after, root), &removed)),
            without_identity(&without_working_dates(&tree_under(before, root), &removed)),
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
        false,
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
        false,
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
        without_working_dates(&tree_under(&fake.tree(), "C:/src"), &[]),
        without_working_dates(
            &drop_under(&tree_under(&before, "C:/src"), "C:/src/sub"),
            &[]
        )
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
        false,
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
        false,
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
        false,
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

/// Where files have no identity, a move could not prove what it deletes and is refused.
/// A copy deletes nothing and goes ahead, unless its own path shows that it would be a
/// copy onto or into itself.
#[test]
fn without_identities_only_plain_copies_run() {
    for fixture in [fixture_opaque as fn() -> FakeFs, fixture_fat_stick] {
        let mut fake = fixture();
        let before = tree_without_journal(&fake.tree());
        let outcome = do_run(
            &mut fake,
            &move_req(&["N:/remote.txt", "N:/pack"], "C:/src"),
            &Decisions::default(),
            &journal(1),
        )
        .expect("planning only reads");
        assert_eq!(outcome.refused.len(), 2, "{outcome:?}");
        assert!(!outcome.completed);
        assert_eq!(tree_without_journal(&fake.tree()), before);

        let mut engine = Engine::new(&mut fake);
        assert_eq!(
            engine.plan(&copy_req(&["N:/remote.txt"], "N:/")),
            Err(PlanError::SourceIsDestination(PathBuf::from(
                "N:/remote.txt"
            )))
        );
        let into_itself = engine
            .plan(&copy_req(&["N:/pack"], "N:/pack/inner"))
            .expect("planning only reads");
        assert_eq!(
            into_itself.refused[0].refusal,
            Refusal::DestinationInsideSource
        );

        for (n, destination) in [(2, "C:/src"), (3, "N:/dst")] {
            let outcome = do_run(
                &mut fake,
                &copy_req(&["N:/remote.txt", "N:/pack"], destination),
                &Decisions::default(),
                &journal(n),
            )
            .expect("the copy runs");
            assert!(outcome.completed, "{outcome:?}");
            assert_eq!(
                contents_at(&fake, &format!("{destination}/pack/inner/deep.txt")),
                b"deep"
            );
            let undone =
                undo::undo(&mut fake, &journal(n), &journal(n + 10), t0()).expect("the undo runs");
            assert!(undone.completed, "{undone:?}");
            assert_eq!(
                without_working_dates(&tree_without_journal(&fake.tree()), &[]),
                without_working_dates(&before, &[]),
                "a copy is held, proven by its content and removed without an identity"
            );
        }
        assert_eq!(fake.holds_active(), 0);
    }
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
        false,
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

/// Only a copy or a move replaces a file. A new name for one, or for a new folder, does not.
#[test]
fn a_rename_and_a_new_folder_never_replace() {
    let rename = Request::Rename {
        path: PathBuf::from("C:/src/f1.txt"),
        new_name: "f2.txt".to_string(),
    };
    let new_folder = Request::NewFolder {
        parent: PathBuf::from("C:/src"),
        name: "f2.txt".to_string(),
    };
    for request in [rename, new_folder] {
        let mut fake = fixture_copy();
        let before = tree_without_journal(&fake.tree());
        let error = do_run(
            &mut fake,
            &request,
            &choice_decisions(ConflictChoice::Replace),
            &journal(1),
        )
        .expect_err("nothing is replaced");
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
                false,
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
    fake.disarm(); // the fresh process the crash model simulates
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

pub mod claims;
pub mod evidence;
pub mod interrupted;
pub mod links_and_metadata;
pub mod lost_renames;
pub mod mutations;
pub mod ownership;
pub mod recovery;
pub mod recycle;
pub mod replace;
pub mod replace_checks;
pub mod sweeps;
