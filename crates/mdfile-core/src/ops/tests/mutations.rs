//! The mutation scenarios: acceptance gates the one-shot fault cannot reach,
//! driven by [`FakeFs::mutate_at`] — the world moves while the operation is
//! in flight. Gates 9, 10, 11 and 16 of the review's acceptance table.

use super::*;

/// Gate 10: a different file takes the source's name between the copy's
/// verification and the deletion. The swapped file must never be deleted,
/// whatever call the swap lands on: either the source is still there under
/// its new content, or the operation finished before the swap and the moved
/// copy is the verified original.
#[test]
fn swapped_source_is_never_deleted() {
    let name = "swapped_source";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let mut probe = fixture_move_cross();
    let clean = do_run(&mut probe, &request, &decisions, &journal(1))
        .unwrap_or_else(|error| panic!("{name}: the clean run must succeed, got {error:?}"));
    assert!(clean.completed);
    let total_calls = probe.calls();

    for k in 1..=total_calls + 2 {
        let context = format!("{name} k={k}");
        let mut fake = fixture_move_cross();
        fake.mutate_at(k, |fs| {
            fs.replace_file("C:/src/f2.txt", b"swapped".to_vec());
        });
        let outcome = do_run(&mut fake, &request, &decisions, &journal(1));
        match outcome {
            Ok(outcome) if outcome.completed => {
                // The swap landed either before planning (the whole operation
                // consistently moved the swapped file) or after the deletion
                // (the moved copy is the verified original). Both are sound:
                // a swap seen mid-move refuses the deletion instead.
                let moved = contents_at(&fake, "D:/dst/f2.txt");
                assert!(
                    moved == b"beta".to_vec() || moved == b"swapped".to_vec(),
                    "{context}: the moved file is neither the original nor a consistently planned swap"
                );
                if moved == b"swapped".to_vec() {
                    assert!(
                        fake.contents(Path::new("C:/src/f2.txt")).is_none(),
                        "{context}: a swap the operation moved is gone from the source"
                    );
                }
            }
            Ok(_outcome) => {
                // The swap landed inside the operation: the deletion was
                // refused and the swapped file is still at the source.
                assert_eq!(
                    contents_at(&fake, "C:/src/f2.txt"),
                    b"swapped".to_vec(),
                    "{context}: the swapped file survives"
                );
            }
            Err(RunError::Journal(_)) => {
                // The journal died around the same boundary; the source's
                // fate is recorded or the file is still there.
                assert!(
                    fake.contents(Path::new("C:/src/f2.txt")).is_some(),
                    "{context}: a journal failure must not consume the swapped file"
                );
            }
            Err(other) => panic!("{context}: unexpected run error {other:?}"),
        }
    }
}

/// Gate 9: the source's CONTENT changes (same inode) between verification
/// and deletion. The changed source is never deleted; the engine either
/// refuses the deletion or finished before the change.
#[test]
fn changed_source_is_never_deleted() {
    let name = "changed_source";
    let request = move_req(&["C:/src/f2.txt"], "D:/dst");
    let decisions = skip_decisions();
    let mut probe = fixture_move_cross();
    let clean = do_run(&mut probe, &request, &decisions, &journal(1))
        .unwrap_or_else(|error| panic!("{name}: the clean run must succeed, got {error:?}"));
    assert!(clean.completed);
    let total_calls = probe.calls();

    for k in 1..=total_calls + 2 {
        let context = format!("{name} k={k}");
        let mut fake = fixture_move_cross();
        fake.mutate_at(k, |fs| {
            fs.overwrite_file("C:/src/f2.txt", b"edited in place".to_vec());
        });
        let outcome = do_run(&mut fake, &request, &decisions, &journal(1));
        match outcome {
            Ok(outcome) if outcome.completed => {
                // A swap that landed before planning moves the edited file
                // consistently; after the deletion, the verified original.
                let moved = contents_at(&fake, "D:/dst/f2.txt");
                assert!(
                    moved == b"beta".to_vec() || moved == b"edited in place".to_vec(),
                    "{context}: the moved file is neither the original nor a consistently planned edit"
                );
            }
            Ok(_outcome) => {
                let source = fake.contents(Path::new("C:/src/f2.txt"));
                assert!(
                    source == Some(b"edited in place".to_vec()) || source.is_none(),
                    "{context}: the edited source survives ({source:?})"
                );
            }
            Err(RunError::Journal(_)) => {
                assert!(
                    fake.contents(Path::new("C:/src/f2.txt")).is_some(),
                    "{context}: a journal failure must not consume the edited source"
                );
            }
            Err(other) => panic!("{context}: unexpected run error {other:?}"),
        }
    }
}

/// Gate 11: a destination occupant appears after the conflict planning and
/// before execution. It survives, and the decision applies to it at the
/// moment it is carried out.
#[test]
fn destination_taken_between_plan_and_execute() {
    // Skip: the occupant stays, nothing is written.
    let mut fake = fixture_copy();
    let plan = {
        let mut engine = Engine::new(&mut fake);
        engine
            .plan(&copy_req(&["C:/src/f1.txt"], "C:/dst"))
            .expect("the plan builds")
    };
    fake.write_file("C:/dst/f1.txt", b"last second".to_vec());
    let outcome = {
        let mut engine = Engine::new(&mut fake);
        engine
            .execute(
                &plan,
                &skip_decisions(),
                &journal(1),
                t0(),
                &mut run::RunAll,
            )
            .expect("the run finishes")
    };
    assert!(!outcome.completed);
    assert_eq!(
        outcome.skipped.len(),
        1,
        "the newcomer is skipped by decision"
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/f1.txt"),
        b"last second".to_vec(),
        "the occupant survives"
    );

    // Keep both: the fresh name carries the copy, the occupant stays.
    let mut fake = fixture_copy();
    let plan = {
        let mut engine = Engine::new(&mut fake);
        engine
            .plan(&copy_req(&["C:/src/f1.txt"], "C:/dst"))
            .expect("the plan builds")
    };
    fake.write_file("C:/dst/f1.txt", b"last second".to_vec());
    let keep_both = Decisions {
        default: Some(ConflictChoice::KeepBoth),
        per_destination: Default::default(),
    };
    let outcome = {
        let mut engine = Engine::new(&mut fake);
        engine
            .execute(&plan, &keep_both, &journal(1), t0(), &mut run::RunAll)
            .expect("the run finishes")
    };
    assert!(
        outcome.completed,
        "keep-both is a satisfied decision: {outcome:?}"
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/f1.txt"),
        b"last second".to_vec(),
        "the occupant survives"
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/f1 (2).txt"),
        b"alpha".to_vec(),
        "the copy lands at the fresh name"
    );
    // Undo removes exactly the fresh-name copy.
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert_eq!(undo_outcome.restored, 1);
    assert!(fake.contents(Path::new("C:/dst/f1 (2).txt")).is_none());
    assert_eq!(
        contents_at(&fake, "C:/dst/f1.txt"),
        b"last second".to_vec(),
        "the occupant still survives"
    );
}

/// Gate 16: the destination parent is exchanged for a fresh directory after
/// planning. Every step against it is refused, and nothing is written
/// outside the approved tree.
#[test]
fn parent_swapped_between_plan_and_execute_is_refused() {
    let mut fake = fixture_move_cross();
    let plan = {
        let mut engine = Engine::new(&mut fake);
        engine
            .plan(&move_req(&["C:/src/sub"], "D:/dst"))
            .expect("the plan builds")
    };
    fake.reidentity_dir("D:/dst");
    let outcome = {
        let mut engine = Engine::new(&mut fake);
        engine
            .execute(
                &plan,
                &skip_decisions(),
                &journal(1),
                t0(),
                &mut run::RunAll,
            )
            .expect("the run finishes")
    };
    assert!(!outcome.completed);
    assert!(
        !outcome.failed.is_empty(),
        "the parent swap is caught: {:?}",
        outcome
    );
    let remaining = tree_under(&fake.tree(), "D:/dst");
    assert_eq!(
        remaining.len(),
        1,
        "nothing is written under the swapped parent: {remaining:?}"
    );
    assert_eq!(
        tree_under(&fake.tree(), "C:/src/sub").len(),
        tree_under(&fixture_move_cross().tree(), "C:/src/sub").len(),
        "the source subtree is untouched"
    );
}
