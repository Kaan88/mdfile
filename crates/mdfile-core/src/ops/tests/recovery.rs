//! The crash-recovery acceptance tests (PLAN §9 task 2; the reconciliation
//! table of PLAN §5.4).
//!
//! Every arm simulates one power loss: [`FakeFs::crash_at`] lets the n-th
//! counted call finish and then collapses the world exactly as the fake's
//! crash model does — visible writes lose everything not flushed, unflushed
//! journal lines are lost, holds die with the process. The crashed journal is
//! then reconciled with [`reconcile`] and the job is finished by
//! [`Engine::resume`] onto a fresh journal; the crashed journal itself is
//! never deleted or written.
//!
//! The centre is the resume invariant: for every operation kind and every
//! crash point `k` of an uninterrupted run, resuming lands exactly on the
//! clean run's tree — or, where the crash model honestly leaves a file whose
//! ownership cannot be established (a destination written inside the call
//! that crashed, whose `DestIdentity` line was still in the volatile buffer),
//! resume keeps that file, reports it, and refuses to claim completion,
//! exactly as PLAN §5.4's table demands ("a real-name file whose ownership or
//! contents cannot be established: keep it and report it"; "its full size
//! never counts as proof that it is complete"). The pinned survivor
//! scenarios below (accepted, declined, foreign, uncertain, source changed,
//! torn tail) drive each row of that table in isolation.
//!
//! ---- honest gaps and pinned assumptions ----
//!
//! 1. A crash before the plan record was durable (fewer than two durable
//!    journal lines) pre-empted the job entirely: nothing ran before the
//!    plan flushed, so `reconcile` may honestly refuse the shape
//!    (`NoJournal` for a store that never got a header). Those arms assert
//!    only that the tree is exactly as it started.
//! 2. The sweep's universal completion claim is asserted whenever resume
//!    claims completion; the arms where the table's keep-and-report row
//!    applies assert kept-and-reported instead. The resume-to-completion
//!    cells that the journal proves outright — `OursIncomplete` (identity
//!    recorded), `SourceDeletePending` (copy verified, deletion owed), and a
//!    durable `DeleteIntent` whose source is already gone (the deletion
//!    happened; only its line was lost) — must land on the clean tree, and
//!    the tests say so through the shared harness.
//! 3. Tree comparisons across fixture instances strip identities (each
//!    instance allocates fresh ones) and exclude the journal volume, the way
//!    the existing tests exclude it; file contents are compared byte for
//!    byte over the relevant roots.
//! 4. `reconcile`'s unknown-record refusal is pinned over in `recover.rs`'s
//!    own tests (a hand-built checksum-valid line of an unknown kind); this
//!    file pins the `NoJournal` refusal.
//! 5. `resume` takes one `Instant` for the whole run, as `execute` does.
//! 6. The reconciliation is assumed to cover every planned step under the
//!    plan's step numbers, and resume is assumed to journal onto the fresh
//!    journal what it accepted, so undo can reverse it (the survivor test
//!    leans on that).

use super::*;
use crate::ops::recover::{Reconciliation, RecoverError, StepState, StepVerdict, reconcile};
use std::time::Instant;

// ---- harness ----------------------------------------------------------------

/// Cross-world tree comparison: identities differ between fixture
/// instances, and the journal files are the runs' own metadata — compare
/// everything else exactly.
fn comparable(fake: &FakeFs) -> Vec<fake::FakePathInfo> {
    settled(&without_identity(&tree_without_journal(&fake.tree())))
}

/// Every file's bytes under any of `roots`, keyed by normalized path.
fn contents_of_roots(fake: &FakeFs, roots: &[String]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for root in roots {
        out.extend(contents_under(fake, root));
    }
    out
}

/// `resume` takes one `Instant` for the whole run, as `execute` does; a
/// fresh tick per call keeps the time-based batch flush inert for exactly
/// the duration of one resume.
fn resume_now() -> Instant {
    t0()
}

/// A control that observes nothing and never cancels: resume runs to the
/// end, exactly like `RunAll`, with its own name so failures name the
/// recovery harness.
struct ResumeProgress;

impl JobControl for ResumeProgress {}

/// The clean run's fixed points, measured once on a probe fixture.
struct CleanRun {
    /// Counted [`Fs`] calls of the uninterrupted run.
    total_calls: usize,
    /// The run's first verified source removal, when the operation moves.
    first_remove_via: Option<usize>,
    /// The untouched fixture tree (identity-stripped, journals excluded).
    before: Vec<fake::FakePathInfo>,
    /// The finished tree (identity-stripped, journals excluded).
    tree: Vec<fake::FakePathInfo>,
    /// The finished file contents over [`CleanRun::roots`].
    contents: BTreeMap<String, Vec<u8>>,
    roots: Vec<String>,
}

fn snapshot_clean(
    name: &str,
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    roots: &[&str],
) -> CleanRun {
    let roots: Vec<String> = roots.iter().map(|root| (*root).to_string()).collect();
    let mut probe = fixture();
    let before = comparable(&probe);
    let outcome = do_run(&mut probe, request, decisions, &journal(1))
        .unwrap_or_else(|error| panic!("{name}: the clean run must succeed, got {error:?}"));
    assert!(outcome.completed, "{name}: the clean run must complete");
    CleanRun {
        total_calls: probe.calls(),
        first_remove_via: probe.remove_via_calls().first().copied(),
        before,
        tree: comparable(&probe),
        contents: contents_of_roots(&probe, &roots),
        roots,
    }
}

/// One crashed world: the n-th call of the request finishes, then the power
/// goes. The armed crash is disarmed afterwards so it cannot fire inside a
/// later reconcile or resume.
fn crashed_world(
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    k: usize,
) -> FakeFs {
    cut_world(fixture, request, decisions, FakeFs::crash_at, k)
}

/// [`crashed_world`], cut the way `cut` arms.
fn cut_world(
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    cut: fn(&mut FakeFs, usize),
    k: usize,
) -> FakeFs {
    let mut fake = fixture();
    cut(&mut fake, k);
    let _ = do_run(&mut fake, request, decisions, &journal(1));
    fake.disarm();
    fake
}

/// The first crash point whose crashed world satisfies `planted`, swept
/// deterministically over the probe's call count (plus the sweeps' margin
/// of two), power cuts first and then deaths of the process, which leave the journal's
/// last lines. Panics when no point produces the wanted world.
fn find_crash_world(
    name: &str,
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    total_calls: usize,
    planted: &dyn Fn(&mut FakeFs) -> bool,
) -> (usize, FakeFs) {
    let last = total_calls + 2;
    for cut in [FakeFs::crash_at, FakeFs::kill_at] {
        for k in 1..=last {
            let mut fake = cut_world(fixture, request, decisions, cut, k);
            if planted(&mut fake) {
                return (k, fake);
            }
        }
    }
    panic!("{name}: no crash point in 1..={last} produced the planted world");
}

/// Whether `path` is reported anywhere in the outcome (skipped, uncertain,
/// failed or left behind) — the honest-report check for the rows of the
/// reconciliation table whose reporting field is the runner's choice.
fn reported_anywhere(outcome: &Outcome, path: &str) -> bool {
    let target = norm(path);
    outcome
        .skipped
        .iter()
        .any(|skipped| norm(&skipped.path.to_string_lossy()) == target)
        || outcome
            .uncertain
            .iter()
            .any(|kept| norm(&kept.to_string_lossy()) == target)
        || outcome
            .failed
            .iter()
            .any(|failed| norm(&failed.path.to_string_lossy()) == target)
        || outcome
            .sources_left
            .iter()
            .any(|left| norm(&left.to_string_lossy()) == target)
}

/// What one crash-and-resume arm produced.
struct CrashResumeArm {
    /// The reconciliation of the crashed journal, when one was possible.
    reconciliation: Option<Reconciliation>,
    /// The resumed outcome (or the stopped partial outcome), when resume ran.
    resumed: Option<Outcome>,
    /// The world after resume, identity-stripped, journals excluded.
    final_tree: Vec<fake::FakePathInfo>,
}

/// THE resume invariant for one crash point: crash at `k`, reconcile the
/// crashed journal, resume onto a fresh journal with survivors accepted.
///
/// When resume claims completion, the world must be exactly the clean run's
/// tree and contents, with no source left behind and the fresh journal
/// recording the completion. When it does not — the arms where the crash
/// left a file the journal cannot prove ours — resume must keep that file,
/// report it, and not claim completion. A crash before the plan was durable
/// pre-empted the job: the tree must be exactly as it started.
#[allow(clippy::too_many_arguments)]
fn crash_and_resume_case(
    name: &str,
    k: usize,
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    kind: OpKind,
    clean: &CleanRun,
) -> CrashResumeArm {
    let context = format!("{name} k={k}");
    let mut fake = crashed_world(fixture, request, decisions, k);
    let durable = fake.journal_durable_line_count(&journal(1));
    if durable < 2 {
        // The plan never became durable, so nothing may have run.
        assert_eq!(
            comparable(&fake),
            clean.before,
            "{context}: a crash before the plan was durable must leave the tree untouched"
        );
        assert_eq!(fake.holds_active(), 0, "{context}: no hold may survive");
        let final_tree = comparable(&fake);
        return CrashResumeArm {
            reconciliation: None,
            resumed: None,
            final_tree,
        };
    }
    let reconciliation = reconcile(&mut fake, &journal(1)).unwrap_or_else(|error| {
        panic!("{context}: reconcile of a journal with {durable} durable lines failed: {error:?}")
    });
    assert_eq!(
        reconciliation.kind, kind,
        "{context}: reconcile must read the journal's own operation kind"
    );
    let uncertain: Vec<PathBuf> = reconciliation
        .uncertain
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    // The cell's expected class, decided from the reconciliation BEFORE
    // resume runs: a crash whose verdicts name no ask (uncertain, foreign,
    // changed source) owes a completed job on the clean tree — the resume
    // invariant. A cell with an ask must keep those files byte-identical
    // and report, never claim completion. Pinned per cell so a regression
    // that quietly turns a clean cell into kept-and-reported (or the
    // reverse) cannot pass.
    // The other asks name files too: a foreign file at the destination, and a
    // changed source with whatever stands at its destination.
    let mut kept_paths = uncertain.clone();
    for (found, step) in reconciliation.steps.iter().zip(&reconciliation.working) {
        if matches!(
            found.verdict,
            StepVerdict::Foreign | StepVerdict::SourceChanged { .. }
        ) {
            kept_paths.push(step.primary_path().to_path_buf());
            if let Step::CopyFile { source, .. } | Step::Rename { from: source, .. } = step {
                kept_paths.push(source.clone());
            }
        }
    }
    let kept_before: Vec<(PathBuf, Option<Vec<u8>>)> = kept_paths
        .iter()
        .map(|path| (path.clone(), fake.contents(path)))
        .collect();
    let has_ask = reconciliation.steps.iter().any(|found| {
        matches!(
            found.verdict,
            StepVerdict::Uncertain { .. }
                | StepVerdict::Foreign
                | StepVerdict::SourceChanged { .. }
        )
    });
    let resume_result = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine.resume(
            &reconciliation,
            &journal(2),
            decisions,
            true,
            resume_now(),
            &mut progress,
        )
    };
    let resumed = match resume_result {
        Ok(outcome) => {
            if outcome.completed {
                assert!(
                    !has_ask,
                    "{context}: a resume with an outstanding ask may not claim completion: {outcome:?}"
                );
                assert_eq!(
                    comparable(&fake),
                    clean.tree,
                    "{context}: a completed resume must land exactly on the clean run's tree"
                );
                assert_eq!(
                    contents_of_roots(&fake, &clean.roots),
                    clean.contents,
                    "{context}: a completed resume must land exactly on the clean run's contents"
                );
                assert!(
                    outcome.sources_left.is_empty(),
                    "{context}: a completed resume may not leave a source behind: {outcome:?}"
                );
                match reconcile(&mut fake, &journal(2)) {
                    Ok(fresh) => assert!(
                        fresh.done_completed,
                        "{context}: the fresh journal must record the completion resume claims"
                    ),
                    Err(RecoverError::NoJournal) => {}
                    Err(error) => {
                        panic!("{context}: the fresh resume journal does not reconcile: {error:?}")
                    }
                }
            } else {
                assert!(
                    has_ask,
                    "{context}: without a verdict naming an ask, the resume invariant demands \
                     the completed clean tree: {outcome:?}"
                );
                assert!(
                    !(outcome.uncertain.is_empty()
                        && outcome.skipped.is_empty()
                        && outcome.failed.is_empty()
                        && outcome.sources_left.is_empty()),
                    "{context}: an incomplete resume must report what it kept: {outcome:?}"
                );
            }
            Some(outcome)
        }
        Err(RunError::Stopped(partial)) => {
            assert!(
                has_ask,
                "{context}: a stopped resume without an outstanding ask breaks the invariant: {partial:?}"
            );
            assert!(
                !(partial.uncertain.is_empty()
                    && partial.skipped.is_empty()
                    && partial.failed.is_empty()
                    && partial.sources_left.is_empty()),
                "{context}: a stopped resume must report what it kept: {partial:?}"
            );
            Some(*partial)
        }
        Err(error) => panic!("{context}: unexpected resume error {error:?}"),
    };
    // Every survivor the reconciliation named is still there, byte for byte:
    // recovery keeps, it never consumes.
    for (path, before) in &kept_before {
        assert_eq!(
            &fake.contents(path),
            before,
            "{context}: the kept survivor {} changed across the resume",
            path.display()
        );
    }
    for path in &uncertain {
        assert!(
            fake.stat(path).is_ok(),
            "{context}: the reconciliation's uncertain survivor {} may not be destroyed",
            path.display()
        );
    }
    assert_eq!(
        fake.holds_active(),
        0,
        "{context}: no hold may survive the resume"
    );
    let final_tree = comparable(&fake);
    CrashResumeArm {
        reconciliation: Some(reconciliation),
        resumed,
        final_tree,
    }
}

// ---- the resume invariant over every crash point of every operation ----

fn resume_matches_uninterrupted(
    name: &str,
    fixture: fn() -> FakeFs,
    request: &Request,
    kind: OpKind,
    roots: &[&str],
) {
    let decisions = skip_decisions();
    let clean = snapshot_clean(name, fixture, request, &decisions, roots);
    for k in 1..=clean.total_calls + 2 {
        let arm = crash_and_resume_case(name, k, fixture, request, &decisions, kind, &clean);
        // Every arm is checked against its own verdicts, so a classifier that began to
        // ask everywhere would still pass them. What may ask is decided here from the
        // crashed world alone.
        let mut crashed = crashed_world(fixture, request, &decisions, k);
        if let Some(outcome) = arm.resumed
            && !left_unproven(&mut crashed, &journal(1))
        {
            assert!(
                outcome.completed,
                "{name} k={k}: nothing here is in doubt, yet the resume did not finish: \
                 {outcome:?}"
            );
        }
    }
}

#[test]
fn resume_matches_uninterrupted_copy_file() {
    resume_matches_uninterrupted(
        "resume_copy_file",
        fixture_copy,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        OpKind::Copy,
        &["C:/src", "C:/dst"],
    );
}

#[test]
fn resume_matches_uninterrupted_copy_folder() {
    resume_matches_uninterrupted(
        "resume_copy_folder",
        fixture_copy,
        &copy_req(&["C:/src/sub"], "C:/dst"),
        OpKind::Copy,
        &["C:/src", "C:/dst"],
    );
}

#[test]
fn resume_matches_uninterrupted_move_cross_file() {
    resume_matches_uninterrupted(
        "resume_move_cross_file",
        fixture_move_cross,
        &move_req(&["C:/src/f2.txt"], "D:/dst"),
        OpKind::Move,
        &["C:/src", "D:/dst"],
    );
}

#[test]
fn resume_matches_uninterrupted_move_cross_folder() {
    resume_matches_uninterrupted(
        "resume_move_cross_folder",
        fixture_move_cross,
        &move_req(&["C:/src/sub"], "D:/dst"),
        OpKind::Move,
        &["C:/src", "D:/dst"],
    );
}

#[test]
fn resume_matches_uninterrupted_move_same_volume() {
    resume_matches_uninterrupted(
        "resume_move_same_volume",
        fixture_move_same,
        &move_req(&["C:/src/f1.txt"], "C:/dst"),
        OpKind::Move,
        &["C:/src", "C:/dst"],
    );
}

#[test]
fn resume_matches_uninterrupted_rename() {
    // The case-only rename goes through a unique intermediate name: two
    // journalled steps, and a crash may land between them.
    resume_matches_uninterrupted(
        "resume_rename",
        fixture_move_same,
        &Request::Rename {
            path: PathBuf::from("C:/src/f1.txt"),
            new_name: "F1.TXT".to_string(),
        },
        OpKind::Rename,
        &["C:/src"],
    );
}

#[test]
fn resume_matches_uninterrupted_new_folder() {
    resume_matches_uninterrupted(
        "resume_new_folder",
        fixture_copy,
        &Request::NewFolder {
            parent: PathBuf::from("C:/dst"),
            name: "newdir".to_string(),
        },
        OpKind::NewFolder,
        &["C:/dst"],
    );
}

/// The world moves between the crash and the resume, at every crash point: another
/// file at the destination, an edited source, a replaced source. Whatever was put
/// there is still there afterwards, byte for byte, and a changed source keeps
/// whatever stood at its destination.
#[test]
fn what_changed_after_a_crash_is_never_consumed() {
    let (source, destination) = ("C:/src/f2.txt", "D:/dst/f2.txt");
    let request = move_req(&[source], "D:/dst");
    let decisions = skip_decisions();
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &decisions, &journal(1)).expect("the clean run");
    type Plant = fn(&mut FakeFs, &str);
    let plants: [(&str, &str, Plant); 3] = [
        ("foreign destination", destination, |fake, path| {
            fake.replace_file(path, b"planted".to_vec());
        }),
        ("edited source", source, |fake, path| {
            fake.overwrite_file(path, b"planted".to_vec());
        }),
        ("replaced source", source, |fake, path| {
            fake.replace_file(path, b"planted".to_vec());
        }),
    ];
    for (name, planted_at, plant) in plants {
        let (mut asked, mut reached) = (0, 0);
        let cuts = [FakeFs::crash_at, FakeFs::kill_at];
        for (cut, k) in cuts
            .into_iter()
            .flat_map(|cut| (1..=probe.calls()).map(move |k| (cut, k)))
        {
            let context = format!("{name} k={k}");
            let mut fake = cut_world(fixture_move_cross, &request, &decisions, cut, k);
            if fake.contents(Path::new(planted_at)).is_none() {
                continue;
            }
            plant(&mut fake, planted_at);
            let before = [source, destination].map(|path| fake.contents(Path::new(path)));
            let Ok(reconciliation) = reconcile(&mut fake, &journal(1)) else {
                continue;
            };
            reached += 1;
            let ask = reconciliation.steps.iter().any(|found| {
                matches!(
                    found.verdict,
                    StepVerdict::Foreign | StepVerdict::SourceChanged { .. }
                )
            });
            let _ = Engine::new(&mut fake).resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut ResumeProgress,
            );
            let after = [source, destination].map(|path| fake.contents(Path::new(path)));
            if ask {
                // mdfile's own unfinished copy may still be redone from an edited
                // source; the planted file itself stays where it was put.
                asked += 1;
                let planted = usize::from(planted_at == destination);
                assert_eq!(after[planted], before[planted], "{context}");
                assert!(after[0].is_some(), "{context}: the source stays");
            }
            // An edited source may still move, edit and all, when nothing had been
            // copied yet. Its content exists somewhere either way.
            assert!(
                after.contains(&Some(b"planted".to_vec())),
                "{context}: the planted content is gone: {after:?}"
            );
        }
        assert!(
            reached > 5 && asked > 0,
            "{name}: {asked} asks of {reached}"
        );
    }
}

// ---- idempotence and retention ----

/// Resuming a mid-delete crash finishes the move; reconciling the fresh
/// journal then shows a recorded completion, and resuming again on that
/// reconciliation is a pure no-op: no duplicate copies, no second deletion,
/// the same tree.
#[test]
fn resume_is_idempotent() {
    let name = "resume_is_idempotent";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_move_cross,
        &request,
        &decisions,
        &["C:/src", "D:/dst"],
    );
    // The removal is made to fail after its permission was flushed: the copy
    // is verified-durable, the intent is durable, and only the deletion is
    // owed. (A crash cannot plant this world: the fake's crash model lets the
    // run continue past the collapsed state, so the removal would still
    // happen at its own ordinal. A failed call is the honest injection for
    // "the intent stands, the removal did not happen".)
    let context = format!("{name} n={}", clean.first_remove_via.unwrap());
    let mut fake = fixture_move_cross();
    fake.fail_at(
        clean
            .first_remove_via
            .expect("the clean move deletes its source"),
    );
    let _ = do_run(&mut fake, &request, &decisions, &journal(1));
    fake.disarm();
    assert!(
        fake.contents(Path::new("C:/src/f2.txt")).is_some(),
        "{context}: the failed removal keeps the source"
    );
    assert!(
        fake.remove_via_calls().is_empty(),
        "{context}: the injected failure stops the removal itself"
    );
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert_eq!(
        reconciliation.steps.len(),
        2,
        "{context}: the reconciliation covers every planned step"
    );
    assert!(
        matches!(reconciliation.steps[0].verdict, StepVerdict::Completed),
        "{context}: the verified copy is done: {:?}",
        reconciliation.steps[0].verdict
    );
    assert!(
        matches!(
            reconciliation.steps[1].verdict,
            StepVerdict::SourceDeletePending
        ),
        "{context}: only the source deletion is owed: {:?}",
        reconciliation.steps[1].verdict
    );

    let first = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: the first resume failed: {error:?}"))
    };
    assert!(
        first.completed,
        "{context}: the first resume completes: {first:?}"
    );
    assert_eq!(
        contents_at(&fake, "D:/dst/f2.txt"),
        b"beta".to_vec(),
        "{context}: the moved file is at the destination"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: the first resume lands on the clean tree"
    );

    let second_reconciliation = reconcile(&mut fake, &journal(2)).unwrap_or_else(|error| {
        panic!("{context}: the fresh journal does not reconcile: {error:?}")
    });
    assert!(
        second_reconciliation.done_completed,
        "{context}: the fresh journal records the completed move"
    );

    let second = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &second_reconciliation,
                &journal(3),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: the second resume failed: {error:?}"))
    };
    assert!(
        second.completed,
        "{context}: the second resume completes: {second:?}"
    );
    assert_eq!(
        second.copied + second.renamed + second.created_dirs + second.deleted_sources,
        0,
        "{context}: the second resume writes nothing anew: {second:?}"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: the second resume changes nothing"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

/// The crashed journal is part of the record: a resume never deletes it or changes a line
/// of it. It adds who has taken over, and nobody goes on from the old one after that.
#[test]
fn crashed_journal_is_retained() {
    let name = "crashed_journal_is_retained";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_move_cross,
        &request,
        &decisions,
        &["C:/src", "D:/dst"],
    );
    let k = clean
        .first_remove_via
        .expect("the clean move deletes its source")
        - 1;
    let context = format!("{name} k={k}");
    let mut fake = crashed_world(fixture_move_cross, &request, &decisions, k);
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    let lines_before = fake.journal_read(&journal(1)).expect("it reads");
    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        outcome.completed,
        "{context}: resume completes: {outcome:?}"
    );

    // Retained: the original path still exists and still reads.
    assert!(
        fake.journal_durable_line_count(&journal(1)) > 0,
        "{context}: the crashed journal keeps its durable lines"
    );
    let lines_after = fake.journal_read(&journal(1)).expect("it reads");
    assert_eq!(
        lines_after[..lines_before.len()],
        lines_before,
        "{context}: the crashed journal keeps every line"
    );
    assert!(
        matches!(
            &journal_records(&mut fake, &journal(1))
                .last()
                .expect("records")
                .record,
            Record::TakenOver { undo: false, .. }
        ),
        "{context}: and says who took over"
    );

    // Reconciling it again touches nothing — not even the journal volume.
    let tree_before = fake.tree();
    assert_eq!(
        reconcile(&mut fake, &journal(1)).unwrap_err(),
        RecoverError::TakenOver {
            by: journal(2),
            undo: false
        },
        "{context}"
    );
    assert_eq!(
        fake.tree(),
        tree_before,
        "{context}: reconcile must not modify anything, anywhere"
    );
}

// ---- the reconciliation table's rows, one scenario each ----

/// A destination whose completion line was lost in the crash but whose
/// content matches the source: accepting it finishes the job without a
/// second copy. The owner may have put it there as well, so undo over the fresh
/// journal leaves it and says so.
#[test]
fn an_accepted_survivor_is_nobodys_to_undo() {
    let name = "an_accepted_survivor_is_nobodys_to_undo";
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_copy,
        &request,
        &decisions,
        &["C:/src", "C:/dst"],
    );
    // Plant precisely: a crash that leaves the destination written but its
    // completion line not durable (header and plan only), then restore the
    // destination's full content on the same entry — the world as it would
    // have been had the buffers reached the disk.
    let destination = "C:/dst/f1.txt";
    let (k, mut fake) = find_crash_world(
        name,
        fixture_copy,
        &request,
        &decisions,
        clean.total_calls,
        &|fake| {
            fake.journal_durable_line_count(&journal(1)) == 2
                && fake.contents(Path::new(destination)).is_some()
        },
    );
    let context = format!("{name} k={k}");
    fake.overwrite_file(destination, b"alpha".to_vec());
    fake.set_times(destination, info_of(&fake.tree(), "C:/src/f1.txt").times);
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert_eq!(
        reconciliation.steps.len(),
        1,
        "{context}: the reconciliation covers every planned step"
    );
    assert!(
        matches!(
            reconciliation.steps[0].verdict,
            StepVerdict::CompleteSurvivor
        ),
        "{context}: a destination matching the complete source is a survivor, not a doubt: {:?}",
        reconciliation.steps[0].verdict
    );

    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        outcome.completed,
        "{context}: accepting finishes the job: {outcome:?}"
    );
    assert_eq!(
        contents_at(&fake, destination),
        b"alpha".to_vec(),
        "{context}: the accepted survivor keeps its content"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: accepting lands on the clean tree"
    );

    let undo_outcome = undo::undo(&mut fake, &journal(2), &journal(3), t0())
        .expect("{context}: undo runs over the fresh journal");
    assert!(
        undo_outcome.restored == 0 && !undo_outcome.completed,
        "{context}: {undo_outcome:?}"
    );
    assert!(
        undo_outcome
            .kept_reasons()
            .iter()
            .any(|(path, _)| norm(&path.to_string_lossy()) == destination),
        "{context}: the file is named: {undo_outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: undo leaves what the run only accepted"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

/// The same survivor, declined: kept with its content, reported, never
/// counted as copied anew, and the job is not complete.
#[test]
fn survivor_declined_is_kept_and_reported() {
    let name = "survivor_declined_is_kept_and_reported";
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_copy,
        &request,
        &decisions,
        &["C:/src", "C:/dst"],
    );
    let destination = "C:/dst/f1.txt";
    let (k, mut fake) = find_crash_world(
        name,
        fixture_copy,
        &request,
        &decisions,
        clean.total_calls,
        &|fake| {
            fake.journal_durable_line_count(&journal(1)) == 2
                && fake.contents(Path::new(destination)).is_some()
        },
    );
    let context = format!("{name} k={k}");
    fake.overwrite_file(destination, b"alpha".to_vec());
    fake.set_times(destination, info_of(&fake.tree(), "C:/src/f1.txt").times);
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert!(
        matches!(
            reconciliation.steps[0].verdict,
            StepVerdict::CompleteSurvivor
        ),
        "{context}: the planted world is a complete survivor: {:?}",
        reconciliation.steps[0].verdict
    );

    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                false,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        !outcome.completed,
        "{context}: a declined survivor means the job is not complete: {outcome:?}"
    );
    assert_eq!(
        contents_at(&fake, destination),
        b"alpha".to_vec(),
        "{context}: the declined survivor is kept whole"
    );
    assert_eq!(
        outcome.copied, 0,
        "{context}: a declined survivor is not copied anew: {outcome:?}"
    );
    assert!(
        outcome.skipped.iter().any(
            |skipped| norm(&skipped.path.to_string_lossy()) == destination
                && !skipped.reason.is_empty()
        ),
        "{context}: the declined survivor is reported as skipped: {outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: nothing else moved — the kept survivor is the clean content"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

/// A different file took the destination's name after the crash: reported
/// foreign, never touched, never counted, and the job is not complete.
#[test]
fn foreign_occupant_is_never_touched() {
    let name = "foreign_occupant_is_never_touched";
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_copy,
        &request,
        &decisions,
        &["C:/src", "C:/dst"],
    );
    let destination = "C:/dst/f1.txt";
    // A crash that leaves mdfile's own partial with its identity recorded
    // (header, plan, DestIdentity — no completion line), then a different
    // file taking the name.
    let (k, mut fake) = find_crash_world(
        name,
        fixture_copy,
        &request,
        &decisions,
        clean.total_calls,
        &|fake| {
            journal_records(fake, &journal(1)).len() == 3
                && fake.contents(Path::new(destination)).is_some()
        },
    );
    let context = format!("{name} k={k}");
    fake.replace_file(destination, b"foreign".to_vec());
    let planted_tree = comparable(&fake);
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert!(
        matches!(reconciliation.steps[0].verdict, StepVerdict::Foreign),
        "{context}: a different identity is foreign: {:?}",
        reconciliation.steps[0].verdict
    );

    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        !outcome.completed,
        "{context}: a foreign occupant means the job is not complete: {outcome:?}"
    );
    assert_eq!(
        contents_at(&fake, destination),
        b"foreign".to_vec(),
        "{context}: the foreign occupant's content is untouched"
    );
    assert_eq!(
        outcome.copied, 0,
        "{context}: a foreign occupant is not copied over: {outcome:?}"
    );
    assert!(
        reported_anywhere(&outcome, destination),
        "{context}: the foreign occupant is reported: {outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        planted_tree,
        "{context}: resume changed nothing in a foreign-occupant world"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

/// A full-size destination whose ownership cannot be established (its
/// identity line was lost with the volatile buffer): kept and reported —
/// size is never proof, and accepting survivors does not swallow it.
#[test]
fn uncertain_survivor_is_kept_and_reported() {
    let name = "uncertain_survivor_is_kept_and_reported";
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_copy,
        &request,
        &decisions,
        &["C:/src", "C:/dst"],
    );
    let destination = "C:/dst/f1.txt";
    // A crash that leaves the destination present with NO identity recorded,
    // then a full-size wrong-content file on the same entry.
    let (k, mut fake) = find_crash_world(
        name,
        fixture_copy,
        &request,
        &decisions,
        clean.total_calls,
        &|fake| {
            fake.journal_durable_line_count(&journal(1)) == 2
                && fake.contents(Path::new(destination)).is_some()
        },
    );
    let context = format!("{name} k={k}");
    fake.overwrite_file(destination, b"bogus".to_vec());
    let planted_tree = comparable(&fake);
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert!(
        matches!(
            reconciliation.steps[0].verdict,
            StepVerdict::Uncertain { .. }
        ),
        "{context}: full size is not proof — the file is uncertain, not a survivor: {:?}",
        reconciliation.steps[0].verdict
    );
    assert!(
        reconciliation
            .uncertain
            .iter()
            .any(|(path, _)| norm(&path.to_string_lossy()) == destination),
        "{context}: the reconciliation lists the uncertain file: {:?}",
        reconciliation.uncertain
    );

    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        !outcome.completed,
        "{context}: an unprovable file means the job is not complete: {outcome:?}"
    );
    assert_eq!(
        contents_at(&fake, destination),
        b"bogus".to_vec(),
        "{context}: the uncertain survivor is kept untouched"
    );
    assert_eq!(
        outcome.copied, 0,
        "{context}: an uncertain survivor is not copied over: {outcome:?}"
    );
    assert!(
        reported_anywhere(&outcome, destination),
        "{context}: the uncertain survivor is reported: {outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        planted_tree,
        "{context}: resume changed nothing in an uncertain world"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

/// The source changed between the crash and the resume: the changed source
/// and its verified copy are both kept, the deletion never runs, and the
/// job is reported incomplete.
#[test]
fn source_changed_between_crash_and_resume() {
    let name = "source_changed_between_crash_and_resume";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_move_cross,
        &request,
        &decisions,
        &["C:/src", "D:/dst"],
    );
    // Crash after the copy was verified but before the source deletion, so
    // the journal proves the copy while the source is still at home; then
    // edit the source.
    let (k, mut fake) = find_crash_world(
        name,
        fixture_move_cross,
        &request,
        &decisions,
        clean.total_calls,
        &|fake| {
            let records = journal_records(fake, &journal(1));
            records
                .iter()
                .any(|entry| matches!(&entry.record, Record::Verified { step: 0 }))
                && !records
                    .iter()
                    .any(|entry| matches!(&entry.record, Record::DeleteIntent { .. }))
                && fake.contents(Path::new("C:/src/f2.txt")).is_some()
        },
    );
    let context = format!("{name} k={k}");
    fake.overwrite_file("C:/src/f2.txt", b"edited after the crash".to_vec());
    let planted_tree = comparable(&fake);
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert_eq!(
        reconciliation.steps.len(),
        2,
        "{context}: the reconciliation covers every planned step"
    );
    assert!(
        matches!(reconciliation.steps[0].verdict, StepVerdict::Completed),
        "{context}: the verified copy stands: {:?}",
        reconciliation.steps[0].verdict
    );
    assert!(
        matches!(
            reconciliation.steps[1].verdict,
            StepVerdict::SourceChanged { .. }
        ),
        "{context}: an edited source is reported changed: {:?}",
        reconciliation.steps[1].verdict
    );

    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        !outcome.completed,
        "{context}: a changed source means the job is not complete: {outcome:?}"
    );
    assert_eq!(
        contents_at(&fake, "C:/src/f2.txt"),
        b"edited after the crash".to_vec(),
        "{context}: the changed source is NEVER deleted"
    );
    assert_eq!(
        contents_at(&fake, "D:/dst/f2.txt"),
        b"beta".to_vec(),
        "{context}: the verified copy stays"
    );
    assert_eq!(
        outcome.deleted_sources, 0,
        "{context}: the deletion never runs on a changed source: {outcome:?}"
    );
    assert!(
        reported_anywhere(&outcome, "C:/src/f2.txt"),
        "{context}: the changed source is reported: {outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        planted_tree,
        "{context}: resume changed nothing in a changed-source world"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

/// A torn journal tail still reconciles to the valid prefix, and resume
/// finishes the job onto the clean tree.
#[test]
fn torn_tail_reconcile_and_resume() {
    let name = "torn_tail_reconcile_and_resume";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let clean = snapshot_clean(
        name,
        fixture_move_cross,
        &request,
        &decisions,
        &["C:/src", "D:/dst"],
    );
    // Crash mid-job with work left (the copy verified, the deletion owed).
    let (k, mut fake) = find_crash_world(
        name,
        fixture_move_cross,
        &request,
        &decisions,
        clean.total_calls,
        &|fake| {
            let records = journal_records(fake, &journal(1));
            records
                .iter()
                .any(|entry| matches!(&entry.record, Record::Verified { step: 0 }))
                && !records
                    .iter()
                    .any(|entry| matches!(&entry.record, Record::DeleteIntent { .. }))
                && fake.contents(Path::new("C:/src/f2.txt")).is_some()
        },
    );
    let context = format!("{name} k={k}");
    fake.crash_torn_journal();
    let reconciliation = reconcile(&mut fake, &journal(1)).unwrap_or_else(|error| {
        panic!("{context}: the torn journal does not reconcile: {error:?}")
    });
    assert_eq!(
        reconciliation.end,
        journal::JournalEnd::TornTail,
        "{context}: the torn tail is reported as such"
    );

    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &decisions,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        outcome.completed,
        "{context}: resume finishes the job: {outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: the resumed tree is the clean tree"
    );
    assert_eq!(
        contents_of_roots(&fake, &clean.roots),
        clean.contents,
        "{context}: the resumed contents are the clean contents"
    );
    assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
}

// ---- refusals and no-op safety ----

/// A path with no journal is refused, not improvised.
#[test]
fn reconcile_refuses_unknown_journal_shape() {
    let mut fake = fixture_copy();
    match reconcile(&mut fake, &journal(7)) {
        Err(RecoverError::NoJournal) => {}
        Err(error) => panic!("a path with no journal must be NoJournal, got {error:?}"),
        Ok(reconciliation) => panic!(
            "reconciling a path with no journal must fail, got {} steps",
            reconciliation.steps.len()
        ),
    }
    // The unknown-record refusal lives in recover.rs's own tests, which
    // forge a checksum-valid unknown-kind line without forking the writer's
    // format.
}

/// A keep-both decision retargeted the destination, the copy completed at
/// the fresh name, and then the job crashed. The reconciliation carries the
/// retargeted steps and the rewrite records; resume must work on the FRESH
/// name (never re-reading or re-recording the planned one, which the
/// occupant holds), land on the clean tree, and undo of the fresh journal
/// must remove exactly the fresh-name copy, leaving the occupant alone.
#[test]
fn resume_after_keep_both_retarget_uses_the_fresh_name() {
    let name = "resume_after_keep_both_retarget";
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    let keep_both = Decisions {
        default: Some(ConflictChoice::KeepBoth),
        per_destination: Default::default(),
    };
    let clean = snapshot_clean(
        name,
        fixture_keep_both,
        &request,
        &keep_both,
        &["C:/src", "C:/dst"],
    );
    // Plant the world: the retarget journalled, the copy complete at the
    // fresh name, the completion not recorded, the job not done.
    let (k, mut fake) = find_crash_world(
        name,
        fixture_keep_both,
        &request,
        &keep_both,
        clean.total_calls,
        &|fake| {
            let records = journal_records(fake, &journal(1));
            let retargeted = records
                .iter()
                .any(|entry| matches!(&entry.record, Record::Retargeted { .. }));
            let copied = records
                .iter()
                .any(|entry| matches!(&entry.record, Record::Copied { step: 0, .. }));
            retargeted
                && copied
                && !records
                    .iter()
                    .any(|entry| matches!(&entry.record, Record::Done { .. }))
                && fake.contents(Path::new("C:/dst/f1 (2).txt")).is_some()
        },
    );
    let context = format!("{name} k={k}");
    let reconciliation = reconcile(&mut fake, &journal(1))
        .unwrap_or_else(|error| panic!("{context}: reconcile failed: {error:?}"));
    assert!(
        !reconciliation.retargets.is_empty(),
        "{context}: the reconciliation carries the rewrite records"
    );
    let outcome = {
        let mut engine = Engine::new(&mut fake);
        let mut progress = ResumeProgress;
        engine
            .resume(
                &reconciliation,
                &journal(2),
                &keep_both,
                true,
                resume_now(),
                &mut progress,
            )
            .unwrap_or_else(|error| panic!("{context}: resume failed: {error:?}"))
    };
    assert!(
        outcome.completed,
        "{context}: the resumed job completes: {outcome:?}"
    );
    assert_eq!(
        comparable(&fake),
        clean.tree,
        "{context}: the resumed tree is the clean tree (the fresh name, occupant intact)"
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/f1.txt"),
        b"original".to_vec(),
        "{context}: the occupant keeps its bytes"
    );
    // Undo of the resumed job removes exactly the fresh-name copy.
    let undo_outcome = undo::undo(&mut fake, &journal(2), &journal(3), t0())
        .unwrap_or_else(|error| panic!("{context}: undo failed: {error:?}"));
    assert_eq!(
        undo_outcome.restored, 1,
        "{context}: undo removes the one resumed copy"
    );
    assert!(fake.contents(Path::new("C:/dst/f1 (2).txt")).is_none());
    assert_eq!(
        contents_at(&fake, "C:/dst/f1.txt"),
        b"original".to_vec(),
        "{context}: the occupant still keeps its bytes after undo"
    );
}

/// Crash during new-folder creation and during a same-volume rename at
/// every crash point: reconcile plus resume is safe, and a job whose every
/// step recorded complete resumes as a pure no-op.
#[test]
fn resume_of_new_folder_and_rename_are_no_op_safe() {
    let new_folder = Request::NewFolder {
        parent: PathBuf::from("C:/dst"),
        name: "newdir".to_string(),
    };
    no_op_safe_sweep(
        "no_op_new_folder",
        fixture_copy,
        &new_folder,
        OpKind::NewFolder,
        &["C:/dst"],
    );
    let rename = Request::Rename {
        path: PathBuf::from("C:/src/f1.txt"),
        new_name: "F1.TXT".to_string(),
    };
    no_op_safe_sweep(
        "no_op_rename",
        fixture_move_same,
        &rename,
        OpKind::Rename,
        &["C:/src"],
    );
}

fn no_op_safe_sweep(
    name: &str,
    fixture: fn() -> FakeFs,
    request: &Request,
    kind: OpKind,
    roots: &[&str],
) {
    let decisions = skip_decisions();
    let clean = snapshot_clean(name, fixture, request, &decisions, roots);
    for k in 1..=clean.total_calls + 2 {
        let context = format!("{name} k={k}");
        let arm = crash_and_resume_case(name, k, fixture, request, &decisions, kind, &clean);
        // A rename is atomic on the fake and a new folder is one create:
        // the resumed world is the untouched start or exactly the finished
        // job.
        assert!(
            arm.final_tree == clean.before || arm.final_tree == clean.tree,
            "{context}: the resumed tree must be the start or the finished tree, got\n{:?}",
            arm.final_tree
        );
        if let (Some(reconciliation), Some(outcome)) = (&arm.reconciliation, &arm.resumed)
            && outcome.completed
            && reconciliation
                .steps
                .iter()
                .all(|step| matches!(step.state, StepState::Completed))
        {
            assert_eq!(
                outcome.copied + outcome.renamed + outcome.created_dirs + outcome.deleted_sources,
                0,
                "{context}: a resume over a recorded-complete job is a pure no-op: {outcome:?}"
            );
        }
    }
}
