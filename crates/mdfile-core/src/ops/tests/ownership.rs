//! Whose file is it now? The world moves between a run, its recovery and its undo: a copy
//! is edited, a name is given to another file, another mdfile picks up the same journal.
//! In every case the owner's version stays and the report says so.

use super::*;
use crate::ops::recover::{RecoverError, StepVerdict, reconcile};

const EDIT: &[u8] = b"the owner's edit";

fn resume_with(fake: &mut FakeFs, report: &recover::Reconciliation, to: usize) -> Outcome {
    Engine::new(fake)
        .resume(
            report,
            &journal(to),
            &skip_decisions(),
            true,
            t0(),
            &mut run::RunAll,
        )
        .expect("the resume reports")
}

/// Run `request` with a cut after every call and hand each world to `check`.
fn after_every_cut(
    fixture: fn() -> FakeFs,
    request: &Request,
    arm: fn(&mut FakeFs, usize),
    mut check: impl FnMut(usize, FakeFs),
) {
    let mut probe = fixture();
    do_run(&mut probe, request, &skip_decisions(), &journal(1)).expect("the clean run");
    for k in 1..=probe.calls() {
        let mut fake = fixture();
        arm(&mut fake, k);
        let _ = do_run(&mut fake, request, &skip_decisions(), &journal(1));
        fake.disarm();
        check(k, fake);
    }
}

/// Whether the reports name `path` at all.
fn named(outcome: &Outcome, path: &str) -> bool {
    let named = |found: &Path| norm(&found.to_string_lossy()) == norm(path);
    outcome.skipped.iter().any(|item| named(&item.path))
        || outcome.failed.iter().any(|item| named(&item.path))
        || outcome.uncertain.iter().any(|item| named(item))
}

/// The copy's identity is in the journal and its completion is not. An edit since then
/// keeps the identity, and is nobody's to redo.
#[test]
fn an_edited_copy_survives_recovery_whatever_the_journal_got_to_say() {
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "C:/dst");
    for arm in [FakeFs::crash_at, FakeFs::kill_at, FakeFs::kill_mid_copy_at] {
        let mut edited = 0;
        after_every_cut(fixture_copy, &request, arm, |k, mut fake| {
            if fake.contents(Path::new("C:/dst/f1.txt")).is_none() {
                return;
            }
            fake.overwrite_file("C:/dst/f1.txt", EDIT.to_vec());
            edited += 1;
            let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
            assert_ne!(
                report.steps[0].verdict,
                StepVerdict::OursIncomplete,
                "k={k}: the report must not offer to redo an edited file"
            );
            let outcome = resume_with(&mut fake, &report, 2);
            assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), EDIT, "k={k}");
            assert!(!outcome.completed && named(&outcome, "C:/dst/f1.txt"));

            // The job, taken up a second time: from the newer journal, which the old one
            // names.
            assert_eq!(
                reconcile(&mut fake, &journal(1)).unwrap_err(),
                RecoverError::TakenOver {
                    by: journal(2),
                    undo: false
                }
            );
            let report = reconcile(&mut fake, &journal(2)).expect("it reconciles");
            resume_with(&mut fake, &report, 3);
            assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), EDIT, "k={k}");
        });
        assert!(edited > 3, "the edit has to land in some worlds: {edited}");
    }
}

/// An edit after the report was made and before the owner said yes to resuming.
#[test]
fn an_edit_between_the_report_and_the_resume_is_kept() {
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "C:/dst");
    for arm in [FakeFs::crash_at, FakeFs::kill_at] {
        let mut verdicts = Vec::new();
        after_every_cut(fixture_copy, &request, arm, |k, mut fake| {
            if fake.contents(Path::new("C:/dst/f1.txt")).is_none() {
                return;
            }
            let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
            verdicts.push(report.steps[0].verdict.clone());
            fake.overwrite_file("C:/dst/f1.txt", EDIT.to_vec());
            let outcome = resume_with(&mut fake, &report, 2);
            assert!(
                !outcome.completed && named(&outcome, "C:/dst/f1.txt"),
                "k={k}: {outcome:?}"
            );
            let undone =
                undo::undo(&mut fake, &journal(2), &journal(3), t0()).expect("the undo runs");
            assert!(!undone.completed, "k={k}: {undone:?}");
            assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), EDIT, "k={k}");
        });
        assert!(
            verdicts.contains(&StepVerdict::OursIncomplete),
            "{verdicts:?}"
        );
    }
}

/// The permission to delete was on record. What it rested on is gone, so it is void.
#[test]
fn a_recorded_permission_needs_the_copy_it_was_given_for() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut pending = 0;
    after_every_cut(
        fixture_move_cross,
        &request,
        FakeFs::crash_at,
        |k, mut fake| {
            let allowed = journal_records(&mut fake, &journal(1))
                .iter()
                .any(|entry| matches!(entry.record, Record::DeleteIntent { .. }));
            if !allowed || fake.contents(Path::new("C:/src/f1.txt")).is_none() {
                return;
            }
            pending += 1;
            fake.replace_file("D:/dst/f1.txt", b"another file".to_vec());
            let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
            let outcome = resume_with(&mut fake, &report, 2);
            assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha", "k={k}");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"another file");
            assert!(!outcome.completed && !outcome.sources_left.is_empty());
        },
    );
    assert!(pending > 0, "no cut fell between permission and deletion");
}

/// The copy changes in the last moment before its source would go.
#[test]
fn a_copy_that_changes_before_the_deletion_keeps_the_source() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let deletion = probe.remove_via_calls()[0];
    let mut kept = 0;
    for call in deletion - 12..deletion {
        let mut fake = fixture_move_cross();
        fake.mutate_at(call, |fake| {
            fake.overwrite_file("D:/dst/f1.txt", EDIT.to_vec());
        });
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        if fake.contents(Path::new("D:/dst/f1.txt")).as_deref() == Some(EDIT) {
            kept += 1;
            assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha", "call {call}");
        }
        assert_eq!(fake.holds_active(), 0);
    }
    assert!(kept > 0);
}

/// The move copied and could not delete. The owner then deletes the source by hand, or
/// edits it: the copy is the only one with that content, and undo leaves it.
#[test]
fn undoing_half_a_move_keeps_the_last_copy() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let deletion = probe.remove_via_calls()[0];
    let mut halves = 0;
    for call in deletion - 8..=deletion {
        for by_hand in [true, false] {
            let mut fake = fixture_move_cross();
            fake.fail_at(call);
            let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
            fake.disarm();
            if fake.contents(Path::new("C:/src/f1.txt")).is_none()
                || fake.contents(Path::new("D:/dst/f1.txt")).is_none()
            {
                continue;
            }
            halves += 1;
            if by_hand {
                let hold = fake.hold(Path::new("C:/src/f1.txt")).unwrap();
                fake.remove_via(&hold).unwrap();
            } else {
                fake.overwrite_file("C:/src/f1.txt", EDIT.to_vec());
            }
            let undone =
                undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("the undo runs");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha", "call {call}");
            assert!(!undone.completed, "call {call}: {undone:?}");
        }
    }
    assert!(halves > 4);
}

/// The renamed file is gone and another one has its name.
#[test]
fn undoing_a_rename_leaves_another_file_alone() {
    let mut fake = fixture_move_same();
    let request = move_req(&["C:/src/f1.txt"], "C:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
    fake.replace_file("C:/dst/f1.txt", b"another file".to_vec());
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("the undo runs");
    assert!(!undone.completed && undone.restored == 0, "{undone:?}");
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"another file");
    assert!(fake.contents(Path::new("C:/src/f1.txt")).is_none());
}

/// While the job runs in one mdfile, another one neither recovers nor undoes it.
#[test]
fn a_journal_in_use_is_left_alone() {
    let mut fake = fixture_copy();
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    fake.journal_owned_elsewhere("J:/ops/1.journal", true);
    assert_eq!(
        reconcile(&mut fake, &journal(1)).unwrap_err(),
        RecoverError::InUse
    );
    assert_eq!(
        undo::undo(&mut fake, &journal(1), &journal(2), t0()),
        Err(UndoError::InUse(journal(1)))
    );
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"alpha");
    fake.journal_owned_elsewhere("J:/ops/1.journal", false);
    assert!(reconcile(&mut fake, &journal(1)).is_ok());
}

/// What planning refuses and what a copy cannot keep are part of the result, for the run
/// itself and for a resume that only has the journal to go by.
#[test]
fn refusals_and_losses_keep_a_job_from_being_complete() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_fat();
        fake.write_file("C:/precious/keep.txt", b"precious".to_vec());
        fake.set_link("C:/src/sub/link", Reparse::Junction, "C:/precious");
        fake.write_file("C:/src/sub/odd.txt", b"odd".to_vec());
        fake.set_approximate_name("C:/src/sub/odd.txt");
        fake.report_loss_on_copy("E:", "its creation date was not kept");
        fake
    }
    let request = copy_req(
        &["C:/src/sub", "C:/src/f2.txt", "C:/src/sub/s1.txt"],
        "E:/dst",
    );
    let mut fake = fixture();
    let whole = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    assert!(!whole.completed, "{whole:?}");
    let refused: Vec<String> = whole
        .refused
        .iter()
        .map(|item| norm(&item.path.to_string_lossy()))
        .collect();
    assert_eq!(
        refused,
        ["C:/src/sub/link", "C:/src/sub/odd.txt"],
        "the file its folder already covers was copied with it"
    );
    // The stream FAT32 cannot hold, and a creation date for each of the three copies.
    assert_eq!(whole.losses.len(), 4, "{:?}", whole.losses);
    let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
    assert!(report.done_recorded && !report.done_completed);

    after_every_cut(fixture, &request, FakeFs::kill_at, |k, mut fake| {
        let Ok(report) = reconcile(&mut fake, &journal(1)) else {
            return;
        };
        let outcome = resume_with(&mut fake, &report, 2);
        assert!(!outcome.completed, "k={k}");
        assert_eq!(outcome.refused, whole.refused, "k={k}");
        assert!(
            outcome
                .losses
                .iter()
                .any(|loss| loss.reason.contains("stream")),
            "k={k}: {outcome:?}"
        );
    });
}

/// A file larger than FAT32's limit is refused before anything is written.
#[test]
fn a_file_too_large_for_the_volume_is_refused() {
    let mut fake = fixture_copy();
    let tiny = VolumeCaps {
        max_file_bytes: Some(4),
        ..FAT32
    };
    fake.mount("E:", tiny, 1_000_000);
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "E:/");
    let plan = Engine::new(&mut fake).plan(&request).expect("it plans");
    assert_eq!(plan.refused.len(), 1);
    assert_eq!(plan.refused[0].refusal, Refusal::TooLargeForVolume);
}

/// The folder was not there when the job was planned and is now, with dates and
/// attributes of its own.
#[test]
fn a_folder_that_appeared_since_planning_keeps_its_own_dates() {
    let mut fake = fixture_copy();
    let plan = Engine::new(&mut fake)
        .plan(&copy_req(&["C:/src/sub"], "C:/dst"))
        .expect("it plans");
    fake.create_dir("C:/dst/sub");
    fake.set_attrs("C:/dst/sub", Attrs::SYSTEM);
    let own = info_of(&fake.tree(), "C:/dst/sub");
    let outcome = Engine::new(&mut fake)
        .execute(
            &plan,
            &skip_decisions(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("it runs");
    assert!(outcome.completed, "{outcome:?}");
    let now = info_of(&fake.tree(), "C:/dst/sub");
    assert_eq!(
        (now.attrs, now.times.created),
        (own.attrs, own.times.created)
    );
    assert_eq!(
        info_of(&fake.tree(), "C:/dst/sub/deep").times.modified,
        2_200,
        "the folder this run made is dated as planned"
    );
    // Undo takes the copies out and leaves the folder.
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("the undo runs");
    assert!(undone.completed, "{undone:?}");
    assert!(tree_under(&fake.tree(), "C:/dst/sub").len() == 1);
}

/// Whichever is selected first, a file inside a selected folder goes with the folder.
#[test]
fn overlapping_selections_do_not_depend_on_their_order() {
    for sources in [
        ["C:/src/sub", "C:/src/sub/s1.txt", "C:/src/sub/deep"],
        ["C:/src/sub/deep", "C:/src/sub/s1.txt", "C:/src/sub"],
        ["C:/src/sub/s1.txt", "C:/src/sub", "C:/src/sub/deep"],
    ] {
        for (fixture, destination) in [
            (fixture_move_cross as fn() -> FakeFs, "D:/dst"),
            (fixture_move_same, "C:/dst"),
        ] {
            let mut fake = fixture();
            let expected = tree_under(&fake.tree(), "C:/src/sub").len();
            let outcome = do_run(
                &mut fake,
                &move_req(&sources, destination),
                &skip_decisions(),
                &journal(1),
            )
            .expect("it moves");
            assert!(outcome.completed, "{sources:?}: {outcome:?}");
            assert_eq!(
                tree_under(&fake.tree(), &format!("{destination}/sub")).len(),
                expected
            );
            assert!(
                fake.contents(Path::new(&format!("{destination}/s1.txt")))
                    .is_none()
            );
        }
    }
}

/// A cancel whose own journal line fails still reports what the run had done by then.
#[test]
fn a_cancel_that_cannot_be_journalled_reports_the_work_done() {
    struct After(usize);
    impl JobControl for After {
        fn flow(&mut self) -> Flow {
            match self.0.checked_sub(1) {
                Some(left) => {
                    self.0 = left;
                    Flow::Continue
                }
                None => Flow::Cancel,
            }
        }
    }
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "C:/dst");
    let mut stopped = 0;
    for asked in 1..6 {
        for call in 1..60 {
            let mut fake = fixture_copy();
            let Ok(plan) = Engine::new(&mut fake).plan(&request) else {
                continue;
            };
            let planned = fake.calls();
            fake.fail_at(planned + call);
            let result = Engine::new(&mut fake).execute(
                &plan,
                &skip_decisions(),
                &journal(1),
                t0(),
                &mut After(asked),
            );
            let copied = fake.contents(Path::new("C:/dst/f1.txt")).is_some();
            match result {
                Err(RunError::Journal(error)) => {
                    assert!(!copied, "asked={asked} call={call}: {error}");
                }
                Err(RunError::Stopped(partial)) if partial.cancelled => {
                    stopped += 1;
                    assert!(!partial.completed);
                }
                _ => {}
            }
        }
    }
    assert!(stopped > 0);
}

/// Removing mdfile's own unfinished copy can fail; the file is then not left locked.
#[test]
fn a_partial_that_cannot_be_removed_is_let_go() {
    let request = copy_req(&["C:/src/f1.txt"], "C:/dst");
    let mut probe = fixture_copy();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let mut stuck = 0;
    for k in 1..=probe.calls() {
        for later in 1..40 {
            // A world of its own each time: a resume that works leaves no partial.
            let mut fake = fixture_copy();
            fake.kill_mid_copy_at(k);
            let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
            fake.disarm();
            let Ok(report) = reconcile(&mut fake, &journal(1)) else {
                break;
            };
            if report.steps[0].verdict != StepVerdict::OursIncomplete {
                break;
            }
            fake.fail_at(fake.calls() + later);
            let outcome = Engine::new(&mut fake).resume(
                &report,
                &journal(2),
                &skip_decisions(),
                true,
                t0(),
                &mut run::RunAll,
            );
            fake.disarm();
            assert_eq!(fake.holds_active(), 0, "k={k} later={later}");
            if let Ok(outcome) = outcome {
                stuck += usize::from(
                    outcome
                        .failed
                        .iter()
                        .any(|item| item.reason.contains("could not be removed")),
                );
            }
        }
    }
    assert!(stuck > 0, "no removal failed");
}

/// With verification off the copy still reaches the disk before its source goes.
#[test]
fn an_unverified_resume_flushes_the_copy_before_the_source_goes() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let mut moved = 0;
    for k in 1..=probe.calls() {
        let mut fake = fixture_move_cross();
        fake.kill_at(k);
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        fake.disarm();
        let Ok(report) = reconcile(&mut fake, &journal(1)) else {
            continue;
        };
        let _ = Engine::new(&mut fake).resume(
            &report,
            &journal(2),
            &skip_decisions(),
            false,
            t0(),
            &mut run::RunAll,
        );
        if fake.contents(Path::new("C:/src/f1.txt")).is_none() {
            moved += 1;
            assert_eq!(
                fake.durable_contents(Path::new("D:/dst/f1.txt")).as_deref(),
                Some(b"alpha".as_slice()),
                "k={k}"
            );
        }
    }
    assert!(moved > 0);
}

/// Removing what is in a source folder moves its date. Undo gives back the one it had.
#[test]
fn a_moved_folder_comes_back_with_the_date_it_had_before() {
    let mut fake = fixture_move_cross();
    let request = move_req(&["C:/src/sub"], "D:/dst");
    let had = info_of(&fake.tree(), "C:/src/sub/deep");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("the undo runs");
    assert!(undone.completed, "{undone:?}");
    let back = info_of(&fake.tree(), "C:/src/sub/deep");
    assert_eq!((back.times, back.attrs), (had.times, had.attrs));
}
