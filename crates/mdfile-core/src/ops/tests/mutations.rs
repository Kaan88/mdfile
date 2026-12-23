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
    // The destructive boundary: the call at which the source was removed.
    // A swap landing before the deletion call must find the file still at
    // the source; at the deletion call the mutation fires after the removal,
    // and only a later swap may find it gone.
    let delete_boundary = *probe
        .remove_via_calls()
        .last()
        .expect("the clean run deletes its source");

    for k in 1..=total_calls + 2 {
        let context = format!("{name} k={k}");
        let mut fake = fixture_move_cross();
        fake.mutate_at(k, |fs| {
            fs.replace_file("C:/src/f2.txt", b"swapped".to_vec());
        });
        let _outcome = do_run(&mut fake, &request, &decisions, &journal(1));
        // THE invariant against the old H1 bug: when a swap landed after
        // the planner read the source and before the hold, the engine must
        // refuse the deletion — the swapped file stays at the source. A
        // swap the hold blocked never reached the operation (moved beta is
        // the verified original); a swap before planning moved the swapped
        // file consistently.
        let source = fake.contents(Path::new("C:/src/f2.txt"));
        let moved = fake.contents(Path::new("D:/dst/f2.txt"));
        let swap_blocked = fake.blocked_writes().contains(&k);
        if source.is_none() {
            // A late swap (k at or after the removal) finds nothing to swap:
            // source gone with the verified original moved is the sound shape.
            assert!(
                swap_blocked || moved == Some(b"swapped".to_vec()) || k >= delete_boundary,
                "{context}: the source was deleted without either a blocked swap (moved beta), a consistently planned swap (moved swapped), or a late no-op swap; moved={moved:?}"
            );
            if swap_blocked {
                assert_eq!(
                    moved,
                    Some(b"beta".to_vec()),
                    "{context}: a hold-blocked swap leaves the verified original moved"
                );
            }
        } else {
            assert_eq!(
                source,
                Some(b"swapped".to_vec()),
                "{context}: the source's content is the swap, never half of two worlds"
            );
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
    let delete_boundary = *probe
        .remove_via_calls()
        .last()
        .expect("the clean run deletes its source");

    for k in 1..=total_calls + 2 {
        let context = format!("{name} k={k} (delete_boundary={delete_boundary})");
        let mut fake = fixture_move_cross();
        fake.mutate_at(k, |fs| {
            fs.overwrite_file("C:/src/f2.txt", b"edited in place".to_vec());
        });
        let _outcome = do_run(&mut fake, &request, &decisions, &journal(1));
        // THE invariant against the old H1 bug: when an edit landed after
        // the planner read the source and before the hold, the engine must
        // refuse the deletion — the edited file stays at the source. An
        // edit the hold blocked never reached the operation (moved beta is
        // the verified original); an edit before planning moved the edited
        // file consistently.
        let source = fake.contents(Path::new("C:/src/f2.txt"));
        let moved = fake.contents(Path::new("D:/dst/f2.txt"));
        let edit_blocked = fake.blocked_writes().contains(&k);
        if source.is_none() {
            // A late edit (k at or after the removal) finds nothing to edit.
            assert!(
                edit_blocked || moved == Some(b"edited in place".to_vec()) || k >= delete_boundary,
                "{context}: the source was deleted without either a blocked edit (moved beta), a consistently planned edit (moved edited), or a late no-op edit; moved={moved:?}"
            );
            if edit_blocked {
                assert_eq!(
                    moved,
                    Some(b"beta".to_vec()),
                    "{context}: a hold-blocked edit leaves the verified original moved"
                );
            }
        } else {
            assert_eq!(
                source,
                Some(b"edited in place".to_vec()),
                "{context}: the source's content is the edit, never half of two worlds"
            );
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

/// The round-2 review's H2 follow-up: keep-both on a FOLDER whose target
/// name a file holds. The copies land under the fresh folder name and undo
/// removes exactly them, leaving the occupying file alone.
#[test]
fn folder_keep_both_suffix_and_undo() {
    let mut fake = fixture_copy();
    fake.write_file("C:/dst/sub", b"occupying file".to_vec());
    let keep_both = Decisions {
        default: Some(ConflictChoice::KeepBoth),
        per_destination: Default::default(),
    };
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/sub"], "C:/dst"),
        &keep_both,
        &journal(1),
    )
    .expect("the keep-both folder copy succeeds");
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(
        contents_at(&fake, "C:/dst/sub (2)/s1.txt"),
        b"gamma".to_vec(),
        "the subtree copies under the fresh folder name"
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/sub"),
        b"occupying file".to_vec(),
        "the occupying file survives"
    );
    let undo_outcome = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert_eq!(
        undo_outcome.restored, 4,
        "two copies, the fresh folder and its subfolder"
    );
    assert!(
        fake.contents(Path::new("C:/dst/sub (2)")).is_none(),
        "the fresh folder is gone after undo"
    );
    assert_eq!(
        contents_at(&fake, "C:/dst/sub"),
        b"occupying file".to_vec(),
        "the occupying file still survives"
    );
    assert_eq!(
        contents_at(&fake, "C:/src/sub/s1.txt"),
        b"gamma".to_vec(),
        "the source tree is untouched"
    );
}
