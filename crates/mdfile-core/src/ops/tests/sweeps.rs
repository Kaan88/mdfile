//! The sweeps: acceptance gate 1 (fail every filesystem call in sequence)
//! and the crash sweeps that prove the flush discipline survives power loss,
//! plus the mutation scenarios the fake's `mutate_at` hook drives.

use super::*;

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
    assert!(
        clean.completed || !clean.skipped.is_empty(),
        "{name}: the clean run must do all but what was skipped"
    );
    let total_calls = probe.calls();
    let after_tree = tree_without_journal(&probe.tree());

    for n in 1..=total_calls + 2 {
        let context = format!("{name} n={n}");
        let mut fake = fixture();
        let before = tree_without_journal(&fake.tree());
        let source_contents = source_root.map(|root| contents_under(&fake, root));
        eprintln!("[sweep {context}]");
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
                    journal_failed,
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
            Err(RunError::Stopped(partial)) => {
                eprintln!(
                    "[stopped {context}] partial={partial:?} journal={:?}",
                    String::from_utf8_lossy(
                        &fake
                            .journal_read(Path::new("J:/ops/1.journal"))
                            .unwrap_or_default()
                            .concat()
                    )
                );
                // Destructive work stopped at the boundary after a journal
                // failure. The partial outcome reports what happened before
                // it, and the same invariant checks run against it (M4): a
                // real-name survivor may not go unreported.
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
                assert_journal_describes_outcome(
                    &mut fake,
                    &journal(1),
                    &partial,
                    kind,
                    dest_root,
                    pre_existing,
                    true,
                );
                // The journal's valid prefix drives undo: whatever it
                // declines to restore must be reported with a reason. Full
                // tree equality is NOT asserted here — a journal that died
                // mid-run leaves destinations the flushed prefix cannot
                // describe, and reconciling those is the recovery slice's
                // job (M3 task 2); undo-after-any-prefix in full holds on
                // every run where the journal survived, asserted above.
                if let Ok(undo_outcome) = undo::undo(&mut fake, &journal(1), &journal(2), t0()) {
                    for kept in &undo_outcome.kept {
                        assert!(
                            matches!(kept,
                                undo::ItemOutcome::Kept { reason, .. } if !reason.is_empty()),
                            "{context}: undo kept an item without saying why: {kept:?}"
                        );
                    }
                }
                // Holds are deliberately not asserted here: the runner may
                // return early on a journal failure before releasing them.
            }
            Err(RunError::Journal(_)) => {
                eprintln!("[journalfail {context}]");
                // A journal failure outside the step loop (journal creation,
                // or the final Done/flush on a run that otherwise finished):
                // the tree is either untouched or fully finished.
                let current = tree_without_journal(&fake.tree());
                assert!(
                    current == before || current == after_tree,
                    "{context}: only the before or after tree is possible, got
{current:?}
before={before:?}
after={after_tree:?}"
                );
                if atomic {
                    let _ = current;
                }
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
        false,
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
        fake.disarm(); // the fresh process the crash model simulates
        assert_move_sources_accounted(&mut fake, &before, &expected, &journal(1), "C:/src", true);
        assert_crash_complete_copies_sound(&mut fake, &journal(1));
        assert_eq!(
            fake.holds_active(),
            0,
            "{name} n={n}: the crash released every hold"
        );
    }
}

#[test]
fn sweep_move_cross_volume_folder() {
    // The flow with CreateDir, CopyFile, Verify, DeleteSource, ApplyDirTimes
    // and RemoveDirIfEmpty interleaved: the richest sweep of the set (M4).
    fail_sweep(
        "move_cross_volume_folder",
        fixture_move_cross,
        &move_req(&["C:/src/sub"], "D:/dst"),
        &skip_decisions(),
        OpKind::Move,
        "D:/dst",
        Some("C:/src"),
        false,
        &["D:/dst/sentinel.txt"],
    );
}

#[test]
fn sweep_crash_move_cross_volume_folder() {
    // A crash sweep over the folder move, where a batched `Copied` line can
    // become durable at the next boundary while the bytes are still only
    // cached: `assert_crash_complete_copies_sound` is the point.
    let name = "crash_move_cross_volume_folder";
    let request = move_req(&["C:/src/sub"], "D:/dst");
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
        fake.disarm(); // the fresh process the crash model simulates
        assert_move_sources_accounted(&mut fake, &before, &expected, &journal(1), "C:/src", true);
        assert_crash_complete_copies_sound(&mut fake, &journal(1));
        assert_eq!(
            fake.holds_active(),
            0,
            "{name} n={n}: the crash released every hold"
        );
    }
}

#[test]
fn sweep_rename() {
    // A rename is atomic on the fake: after any injected failure the tree is
    // either exactly as it started or exactly finished, and undo puts a
    // finished rename back.
    let name = "rename";
    let request = Request::Rename {
        path: PathBuf::from("C:/src/f1.txt"),
        new_name: "renamed.txt".to_string(),
    };
    let decisions = skip_decisions();
    let mut probe = fixture_move_same();
    let clean = do_run(&mut probe, &request, &decisions, &journal(1))
        .unwrap_or_else(|error| panic!("{name}: the clean run must succeed, got {error:?}"));
    assert!(clean.completed, "{name}: the clean run must complete");
    assert_eq!(clean.renamed, 1);
    let total_calls = probe.calls();
    let after_tree = tree_without_journal(&probe.tree());

    for n in 1..=total_calls + 2 {
        let context = format!("{name} n={n}");
        let mut fake = fixture_move_same();
        let before = tree_without_journal(&fake.tree());
        fake.fail_at(n);
        let result = do_run(&mut fake, &request, &decisions, &journal(1));
        fake.disarm();
        match result {
            Ok(outcome) => {
                let _ = &outcome;
                let current = tree_without_journal(&fake.tree());
                assert!(
                    current == before || current == after_tree,
                    "{context}: only the before or after tree is possible, got
{current:?}
before={before:?}
after={after_tree:?}"
                );
                assert_undo_restores_or_reports(
                    &mut fake,
                    &before,
                    &journal(1),
                    &outcome.uncertain,
                    &journal(2),
                    "C:/src",
                    None,
                );
                assert_eq!(fake.holds_active(), 0, "{context}: no hold survives");
            }
            // A journal failure after the rename happened leaves undo blind
            // until the recovery slice reconciles tree against plan; the
            // atomicity check above is the slice-1 promise.
            Err(RunError::Stopped(_)) | Err(RunError::Journal(_)) => {
                let current = tree_without_journal(&fake.tree());
                assert!(
                    current == before || current == after_tree,
                    "{context}: only the before or after tree is possible, got
{current:?}
before={before:?}
after={after_tree:?}"
                );
            }
            Err(RunError::Plan(_)) => {
                let current = tree_without_journal(&fake.tree());
                assert!(
                    current == before,
                    "{context}: a planning failure must leave the tree untouched"
                );
            }
            Err(other) => panic!("{context}: unexpected run error {other:?}"),
        }
    }
}

#[test]
fn sweep_copy_keep_both() {
    // A keep-both decision on every failure prefix: the original survives,
    // the fresh name carries the copy, and undo removes exactly the copy.
    fail_sweep(
        "copy_keep_both",
        fixture_keep_both,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &Decisions {
            default: Some(ConflictChoice::KeepBoth),
            per_destination: Default::default(),
        },
        OpKind::Copy,
        "C:/dst",
        None,
        false,
        &["C:/dst/sentinel.txt", "C:/dst/f1.txt"],
    );
}

/// One name taken and skipped, the rest done, with every call failing in turn.
#[test]
fn sweep_skipping_a_taken_name() {
    let sources = ["C:/src/f1.txt", "C:/src/f2.txt", "C:/src/sub"];
    fail_sweep(
        "copy_skip",
        interrupted::fixture_taken_names,
        &copy_req(&sources, "D:/dst"),
        &skip_decisions(),
        OpKind::Copy,
        "D:/dst",
        None,
        false,
        &["D:/dst/sentinel.txt", "D:/dst/f1.txt"],
    );
    fail_sweep(
        "move_skip",
        interrupted::fixture_taken_names,
        &move_req(&sources, "D:/dst"),
        &skip_decisions(),
        OpKind::Move,
        "D:/dst",
        Some("C:/src"),
        false,
        &["D:/dst/sentinel.txt", "D:/dst/f1.txt"],
    );
}

/// Two sources of one name that both stay: the second meets the first one's copy.
#[test]
fn sweep_two_sources_of_one_name() {
    let sources = ["C:/src/f1.txt", "C:/src2/f1.txt"];
    let keep_both = choice_decisions(ConflictChoice::KeepBoth);
    fail_sweep(
        "copy_same_names",
        interrupted::fixture_same_names,
        &copy_req(&sources, "D:/dst"),
        &keep_both,
        OpKind::Copy,
        "D:/dst",
        None,
        false,
        &["D:/dst/sentinel.txt"],
    );
    fail_sweep(
        "move_same_names",
        interrupted::fixture_same_names,
        &move_req(&sources, "D:/dst"),
        &keep_both,
        OpKind::Move,
        "D:/dst",
        Some("C:"),
        false,
        &["D:/dst/sentinel.txt"],
    );
}
