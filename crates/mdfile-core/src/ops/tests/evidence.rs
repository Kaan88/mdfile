//! What the journal may claim, and what it must have said by the time something goes
//! wrong. Each test is a way the engine once took a file for its own, forgot what it had
//! made, or reported something as done that was not.

use super::*;
use crate::ops::recover::{RecoverError, StepState, StepVerdict, reconcile};

const EDIT: &[u8] = b"the owner's edit";

pub(super) type Arm = fn(&mut FakeFs, usize);

pub(super) fn keep_both() -> Decisions {
    choice_decisions(ConflictChoice::KeepBoth)
}

pub(super) fn present(fake: &FakeFs, path: &str) -> bool {
    fake.contents(Path::new(path)).is_some()
}

pub(super) fn remove_by_hand(fake: &mut FakeFs, path: &str) {
    let hold = fake.hold(Path::new(path)).expect("the file is there");
    fake.remove_via(&hold).expect("the owner deletes it");
}

pub(super) fn undo_to(fake: &mut FakeFs, from: usize, to: usize) -> undo::UndoOutcome {
    undo::undo(fake, &journal(from), &journal(to), t0()).expect("the undo runs")
}

pub(super) fn kept_reason(undone: &undo::UndoOutcome, path: &str) -> Option<String> {
    undone
        .kept_reasons()
        .into_iter()
        .find(|(kept, _)| norm(&kept.to_string_lossy()) == norm(path))
        .map(|(_, reason)| reason)
}

/// Every world a cut at any call leaves, with the call it was cut at.
pub(super) fn cut_worlds(
    fixture: fn() -> FakeFs,
    request: &Request,
    decisions: &Decisions,
    arm: Arm,
) -> Vec<(usize, FakeFs)> {
    let mut probe = fixture();
    do_run(&mut probe, request, decisions, &journal(1)).expect("the clean run");
    (1..=probe.calls())
        .map(|k| {
            let mut fake = fixture();
            arm(&mut fake, k);
            let _ = do_run(&mut fake, request, decisions, &journal(1));
            fake.disarm();
            (k, fake)
        })
        .collect()
}

/// Recover journal 1 into journal 2; `None` when nothing had been planned yet.
pub(super) fn resume(fake: &mut FakeFs, decisions: &Decisions) -> Option<Outcome> {
    let report = match reconcile(fake, &journal(1)) {
        Ok(report) => report,
        Err(RecoverError::NoJournal) => return None,
        Err(error) => panic!("{error}"),
    };
    Some(
        Engine::new(fake)
            .resume(
                &report,
                &journal(2),
                decisions,
                true,
                t0(),
                &mut run::RunAll,
            )
            .expect("the resume reports"),
    )
}

/// An edit in the moment between the end of the copy and the look at what was copied is
/// the owner's: it is not recorded as the copy, and undo leaves it.
#[test]
fn an_edit_right_after_the_copy_landed_is_kept() {
    for request in [
        copy_req(&["C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt"], "D:/dst"),
    ] {
        let mut probe = fixture_move_cross();
        do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
        let mut edits = 0;
        for k in 1..=probe.calls() {
            let mut fake = fixture_move_cross();
            fake.mutate_at(k, |fake| {
                fake.overwrite_file("D:/dst/f1.txt", EDIT.to_vec());
            });
            let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
            fake.disarm();
            if fake.contents(Path::new("D:/dst/f1.txt")).as_deref() != Some(EDIT) {
                continue;
            }
            edits += 1;
            let undone = undo_to(&mut fake, 1, 2);
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), EDIT, "k={k}");
            assert!(
                kept_reason(&undone, "D:/dst/f1.txt").is_some()
                    || kept_reason(&undone, "C:/src/f1.txt").is_some(),
                "k={k}: {undone:?}"
            );
            assert_eq!(fake.holds_active(), 0);
        }
        assert!(edits > 3, "{edits}");
    }
}

/// The owner's file has the very content that is being copied. The name was taken when
/// the job was planned, both were to be kept, and the job was cut before it got there.
#[test]
fn the_owners_identical_file_is_never_adopted() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.write_file("D:/dst/f1.txt", b"alpha".to_vec());
        fake
    }
    for request in [
        copy_req(&["C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt"], "D:/dst"),
    ] {
        for arm in [FakeFs::kill_at, FakeFs::crash_at, FakeFs::kill_mid_copy_at] {
            for (k, mut fake) in cut_worlds(fixture, &request, &keep_both(), arm) {
                let own = info_of(&fixture().tree(), "D:/dst/f1.txt");
                let Some(outcome) = resume(&mut fake, &keep_both()) else {
                    continue;
                };
                assert!(
                    present(&fake, "D:/dst/f1 (2).txt"),
                    "k={k}: both were to be kept: {outcome:?}"
                );
                undo_to(&mut fake, 2, 3);
                assert_eq!(info_of(&fake.tree(), "D:/dst/f1.txt"), own, "k={k}");
                assert!(
                    present(&fake, "C:/src/f1.txt") || present(&fake, "D:/dst/f1 (2).txt"),
                    "k={k}"
                );
            }
        }
    }
}

/// The same with other content at the name: the answer still holds after the cut.
#[test]
fn keep_both_still_holds_after_a_cut() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
        fake
    }
    let request = copy_req(&["C:/src/f2.txt", "C:/src/f1.txt"], "D:/dst");
    for (k, mut fake) in cut_worlds(fixture, &request, &keep_both(), FakeFs::kill_at) {
        let Some(outcome) = resume(&mut fake, &keep_both()) else {
            continue;
        };
        assert!(outcome.completed, "k={k}: {outcome:?}");
        assert_eq!(contents_at(&fake, "D:/dst/f1 (2).txt"), b"alpha", "k={k}");
        assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"the owner's own");
    }
}

/// The process dies in the middle of a file. The journal has said whose file that is, so
/// it is made again without a question.
#[test]
fn a_copy_cut_in_the_middle_is_made_again() {
    for request in [
        copy_req(&["C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt"], "D:/dst"),
    ] {
        let mut halves = 0;
        let cut = cut_worlds(
            fixture_move_cross,
            &request,
            &skip_decisions(),
            FakeFs::kill_mid_copy_at,
        );
        for (k, mut fake) in cut {
            if fake
                .contents(Path::new("D:/dst/f1.txt"))
                .is_none_or(|found| found == b"alpha")
            {
                continue;
            }
            halves += 1;
            let outcome = resume(&mut fake, &skip_decisions()).expect("there is a plan");
            assert!(outcome.completed, "k={k}: {outcome:?}");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha");
        }
        assert_eq!(halves, 1);
    }
}

/// Two selected folders have one name, and a folder of that name appeared since planning.
/// It belongs to neither, so neither gives it dates or attributes.
#[test]
fn a_folder_that_appeared_takes_no_dates_from_either_of_two() {
    let mut fake = fixture_move_cross();
    for (folder, file) in [("C:/a/x", "1.txt"), ("C:/b/x", "2.txt")] {
        fake.write_file(&format!("{folder}/{file}"), file.as_bytes().to_vec());
        fake.set_attrs(folder, Attrs::HIDDEN);
        fake.set_times(
            folder,
            Times {
                created: 5,
                modified: 6,
            },
        );
    }
    let plan = Engine::new(&mut fake)
        .plan(&copy_req(&["C:/a/x", "C:/b/x"], "D:/dst"))
        .expect("it plans");
    fake.create_dir("D:/dst/x");
    let own = info_of(&fake.tree(), "D:/dst/x");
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
    let now = info_of(&fake.tree(), "D:/dst/x");
    assert_eq!(
        (now.attrs, now.times.created),
        (own.attrs, own.times.created)
    );
    assert_ne!(now.times.modified, 6);
}

/// The destination was exchanged for a junction. The folder of the planned name behind it
/// is refused, and gets no dates either.
#[test]
fn a_folder_that_was_refused_is_not_dated() {
    let mut fake = fixture_move_cross();
    fake.create_dir("D:/other");
    fake.create_dir("D:/other/sub");
    let plan = Engine::new(&mut fake)
        .plan(&copy_req(&["C:/src/sub"], "D:/dst"))
        .expect("it plans");
    fake.link_over("D:/dst", "D:/other");
    let behind = tree_under(&fake.tree(), "D:/other");
    let outcome = Engine::new(&mut fake)
        .execute(
            &plan,
            &skip_decisions(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("it runs");
    assert!(!outcome.completed && !outcome.failed.is_empty());
    assert_eq!(tree_under(&fake.tree(), "D:/other"), behind);
}

/// A folder the job made became a junction before the job was taken up again.
#[test]
fn a_resume_writes_nothing_through_a_link() {
    let request = copy_req(&["C:/src/sub"], "D:/dst");
    let mut swapped = 0;
    for (k, mut fake) in cut_worlds(
        fixture_move_cross,
        &request,
        &skip_decisions(),
        FakeFs::kill_at,
    ) {
        if !fake.tree().iter().any(|info| info.path == "D:/dst/sub") {
            continue;
        }
        swapped += 1;
        fake.create_dir("D:/precious");
        fake.link_over("D:/dst/sub", "D:/precious");
        let behind = tree_under(&fake.tree(), "D:/precious");
        let outcome = resume(&mut fake, &skip_decisions()).expect("there is a plan");
        assert_eq!(tree_under(&fake.tree(), "D:/precious"), behind, "k={k}");
        assert!(!outcome.completed, "k={k}: {outcome:?}");
    }
    assert!(swapped > 5);
}

/// The same with a plain folder: what is put in it is still copied, but it is not the
/// job's folder any more, to remove or to date.
#[test]
fn a_folder_that_took_the_place_of_ours_is_not_ours() {
    let request = copy_req(&["C:/src/sub"], "D:/dst");
    let mut swapped = 0;
    for (k, mut fake) in cut_worlds(
        fixture_move_cross,
        &request,
        &skip_decisions(),
        FakeFs::kill_at,
    ) {
        let recorded = journal_records(&mut fake, &journal(1)).iter().any(|entry| {
            matches!(&entry.record, Record::FolderCreated { path, .. } if norm(path) == "D:/dst/sub")
        });
        if !recorded {
            continue;
        }
        swapped += 1;
        fake.reidentity_dir("D:/dst/sub");
        let own = info_of(&fake.tree(), "D:/dst/sub");
        resume(&mut fake, &skip_decisions()).expect("there is a plan");
        let now = info_of(&fake.tree(), "D:/dst/sub");
        assert_eq!(
            (now.attrs, now.times.created),
            (own.attrs, own.times.created),
            "k={k}"
        );
        undo_to(&mut fake, 2, 3);
        assert!(
            fake.tree().iter().any(|info| info.path == "D:/dst/sub"),
            "k={k}: undo removed the owner's folder"
        );
    }
    assert!(swapped > 5);
}

/// FAT gives folders no identity. What the journal says the job made is still the job's
/// after a resume, and undo removes it without a question.
#[test]
fn a_resume_on_fat_remembers_the_folders_the_job_made() {
    let request = copy_req(&["C:/src/sub"], "N:/dst");
    let mut remembered = 0;
    for (k, mut fake) in cut_worlds(
        fixture_fat_stick,
        &request,
        &skip_decisions(),
        FakeFs::kill_at,
    ) {
        let made: Vec<String> = journal_records(&mut fake, &journal(1))
            .into_iter()
            .filter_map(|entry| match entry.record {
                Record::FolderCreated { path, .. } => Some(path),
                _ => None,
            })
            .collect();
        if resume(&mut fake, &skip_decisions()).is_none() {
            continue;
        }
        let undone = undo_to(&mut fake, 2, 3);
        for folder in &made {
            remembered += 1;
            assert!(
                kept_reason(&undone, folder).is_none_or(|reason| reason.contains("not empty")),
                "k={k}: {undone:?}"
            );
        }
    }
    assert!(remembered > 10);
}

/// The folder a file was moved out of is gone by the time the move is undone.
#[test]
fn undoing_a_move_on_one_volume_brings_the_folder_back() {
    let mut fake = fixture_move_same();
    fake.write_file("C:/one/two/x.txt", b"x".to_vec());
    let request = move_req(&["C:/one/two/x.txt"], "C:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
    for folder in ["C:/one/two", "C:/one"] {
        fake.remove_dir_if_empty(Path::new(folder))
            .expect("the owner tidies up");
    }
    let undone = undo_to(&mut fake, 1, 2);
    assert!(undone.completed, "{undone:?}");
    assert_eq!(contents_at(&fake, "C:/one/two/x.txt"), b"x");
}

/// The original is gone since the copy was made: undo would take the last one there is.
#[test]
fn undoing_a_copy_keeps_the_last_one() {
    let mut fake = fixture_move_cross();
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    remove_by_hand(&mut fake, "C:/src/f1.txt");
    let undone = undo_to(&mut fake, 1, 2);
    assert!(!undone.completed && undone.restored == 1, "{undone:?}");
    assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha");
    assert!(kept_reason(&undone, "D:/dst/f1.txt").is_some_and(|reason| reason.contains("gone")));
    assert!(!present(&fake, "D:/dst/f2.txt"));
}

/// An undo that was cut is not the job it takes back: recovery says what it is, and
/// undoing the job again does the rest.
#[test]
fn a_cut_undo_is_finished_by_undoing_again() {
    let scenarios: [(fn() -> FakeFs, Request); 3] = [
        (fixture_move_cross, move_req(&["C:/src"], "D:/dst")),
        (fixture_move_cross, copy_req(&["C:/src"], "D:/dst")),
        (
            fixture_move_same,
            move_req(&["C:/src/f1.txt", "C:/src/sub"], "C:/dst"),
        ),
    ];
    for (fixture, request) in scenarios {
        let done = || {
            let mut fake = fixture();
            do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it runs");
            fake
        };
        let before = fixture();
        let mut probe = done();
        let begun = probe.calls();
        assert!(undo_to(&mut probe, 1, 2).completed);
        let arms: [(Arm, bool); 3] = [
            (FakeFs::kill_at, false),
            (FakeFs::kill_mid_copy_at, false),
            (FakeFs::crash_at, true),
        ];
        for (arm, power) in arms {
            for k in begun + 1..=probe.calls() {
                let mut fake = done();
                arm(&mut fake, k);
                let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
                fake.disarm();
                let context = format!("{request:?} k={k}");
                let finished = match reconcile(&mut fake, &journal(2)) {
                    Err(RecoverError::Undo { original, finished }) => {
                        assert_eq!(original, journal(1), "{context}");
                        finished
                    }
                    Err(RecoverError::NoJournal) => false,
                    other => panic!("{context}: {other:?}"),
                };
                // Its last line is written by one call and pushed to the device by the next.
                assert!(
                    finished == (k == probe.calls()) || finished && k + 1 == probe.calls(),
                    "{context}"
                );
                match reconcile(&mut fake, &journal(1)) {
                    Ok(report) => assert!(report.done_completed, "{context}"),
                    Err(error) => assert_eq!(
                        error,
                        RecoverError::TakenOver {
                            by: journal(2),
                            undo: true
                        }
                    ),
                }
                if finished {
                    continue;
                }
                let undone = undo_to(&mut fake, 1, 3);
                assert_eq!(undone.completed, undone.kept.is_empty(), "{context}");
                // The power takes what a plain copy had only in memory: undo finds the
                // file changed then, and names it. Nothing else is left to a question.
                assert!(
                    undone.completed || power && matches!(request, Request::Copy { .. }),
                    "{context}: {undone:?}"
                );
                let quiet = |fake: &FakeFs| {
                    without_identity(&without_working_dates(
                        &tree_without_journal(&fake.tree()),
                        &[],
                    ))
                };
                if undone.completed {
                    assert_eq!(quiet(&fake), quiet(&before), "{context}");
                }
                assert_eq!(
                    contents_under(&fake, "C:"),
                    contents_under(&before, "C:"),
                    "{context}: {undone:?}"
                );
                assert_eq!(fake.holds_active(), 0);
            }
        }
    }
}

/// Once a job was gone on with, only the newer journal speaks for it: the old one offers
/// nothing, not even after an undo, and neither can be undone behind the other's back.
#[test]
fn a_journal_that_was_taken_over_offers_nothing() {
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
    for (k, mut fake) in cut_worlds(
        fixture_move_cross,
        &request,
        &skip_decisions(),
        FakeFs::kill_at,
    ) {
        if resume(&mut fake, &skip_decisions()).is_none() {
            continue;
        }
        let continued = RecoverError::TakenOver {
            by: journal(2),
            undo: false,
        };
        assert_eq!(
            reconcile(&mut fake, &journal(1)).unwrap_err(),
            continued,
            "k={k}"
        );
        let tree = fake.tree();
        assert_eq!(
            undo::undo(&mut fake, &journal(1), &journal(4), t0()),
            Err(UndoError::ContinuedIn(journal(2)))
        );
        assert_eq!(fake.tree(), tree);
        undo_to(&mut fake, 2, 3);
        assert_eq!(reconcile(&mut fake, &journal(1)).unwrap_err(), continued);
        assert_eq!(
            reconcile(&mut fake, &journal(2)).unwrap_err(),
            RecoverError::TakenOver {
                by: journal(3),
                undo: true
            }
        );
    }
}

/// The resume is cut as well, at every call. One of the two journals counts, never both,
/// and going on from that one finishes the job with nothing in doubt.
#[test]
fn a_resume_that_was_cut_goes_on_from_the_journal_that_counts() {
    let request = move_req(&["C:/src/f1.txt", "C:/src/sub"], "D:/dst");
    let mut clean = fixture_move_cross();
    do_run(&mut clean, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let cut = |k: usize| {
        let mut fake = fixture_move_cross();
        fake.kill_at(k);
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        fake.disarm();
        fake
    };
    let (mut old, mut new) = (0, 0);
    for k in (1..clean.calls()).step_by(5) {
        let mut probe = cut(k);
        let begun = probe.calls();
        if resume(&mut probe, &skip_decisions()).is_none() {
            continue;
        }
        for later in begun + 1..probe.calls() {
            let mut fake = cut(k);
            fake.kill_at(later);
            if let Ok(report) = reconcile(&mut fake, &journal(1)) {
                let _ = Engine::new(&mut fake).resume(
                    &report,
                    &journal(2),
                    &skip_decisions(),
                    true,
                    t0(),
                    &mut run::RunAll,
                );
            }
            fake.disarm();
            let context = format!("k={k} later={later}");
            let report = match (
                reconcile(&mut fake, &journal(1)),
                reconcile(&mut fake, &journal(2)),
            ) {
                (Ok(report), Err(RecoverError::NoJournal)) => {
                    old += 1;
                    report
                }
                (Err(RecoverError::TakenOver { .. }), Ok(report)) => {
                    new += 1;
                    report
                }
                both => panic!("{context}: {both:?}"),
            };
            let outcome = Engine::new(&mut fake)
                .resume(
                    &report,
                    &journal(3),
                    &skip_decisions(),
                    true,
                    t0(),
                    &mut run::RunAll,
                )
                .expect("the resume reports");
            assert!(outcome.completed, "{context}: {outcome:?}");
            assert_eq!(
                contents_under(&fake, "D:"),
                contents_under(&clean, "D:"),
                "{context}"
            );
        }
    }
    assert!(old > 5 && new > 5, "{old} {new}");
}

/// What a volume drops without a word is found by reading the copy back, and undo says
/// what the way back cost as well.
#[test]
fn a_lost_creation_date_is_reported_both_ways() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut fake = fixture_move_cross();
    fake.lose_creation_on_copy("D:");
    let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
    assert!(!outcome.completed && outcome.deleted_sources == 1);
    assert_eq!(outcome.losses.len(), 1, "{outcome:?}");
    assert!(outcome.losses[0].reason.contains("creation date"));

    let mut fake = fixture_move_cross();
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
    fake.report_loss_on_copy("C:", "the copy did not keep its creation date: refused");
    fake.lose_creation_on_copy("C:");
    let undone = undo_to(&mut fake, 1, 2);
    assert_eq!(undone.restored, 1);
    assert!(!undone.completed, "{undone:?}");
    let losses: Vec<_> = undone.losses.iter().map(|loss| &loss.reason).collect();
    assert_eq!(losses, ["the copy did not keep its creation date: refused"]);
    assert!(
        journal_records(&mut fake, &journal(2))
            .iter()
            .any(|entry| matches!(entry.record, Record::Lost { .. }))
    );
}

/// A cut between the copy and the record of what it lost hides nothing: a journal with the
/// completed copy has the loss in front of it, and a file taken as the result is looked at.
#[test]
fn a_cut_hides_no_loss() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.lose_creation_on_copy("D:");
        fake
    }
    for request in [
        copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
    ] {
        for arm in [FakeFs::kill_at, FakeFs::crash_at] {
            for (k, mut fake) in cut_worlds(fixture, &request, &skip_decisions(), arm) {
                let Some(outcome) = resume(&mut fake, &skip_decisions()) else {
                    continue;
                };
                for path in ["D:/dst/f1.txt", "D:/dst/f2.txt"] {
                    assert!(
                        outcome
                            .losses
                            .iter()
                            .any(|loss| norm(&loss.path.to_string_lossy()) == path)
                            || outcome.uncertain.iter().any(|kept| kept == Path::new(path)),
                        "k={k}: {path}: {outcome:?}"
                    );
                }
            }
        }
    }
}

/// A hundred small files do not cost a hundred trips to the device; every line is in the
/// file all the same when the process dies.
#[test]
fn small_copies_share_their_flushes() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        for n in 0..100 {
            fake.write_file(&format!("C:/many/{n}.txt"), n.to_string().into_bytes());
        }
        fake
    }
    let request = copy_req(&["C:/many"], "D:/dst");
    let mut fake = fixture();
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    assert!(fake.journal_flushes() < 10, "{}", fake.journal_flushes());

    let mut cut = fixture();
    cut.kill_at(fake.calls() - 40);
    let _ = do_run(&mut cut, &request, &skip_decisions(), &journal(1));
    cut.disarm();
    let whole = contents_under(&cut, "D:/dst/many").len();
    let recorded = journal_records(&mut cut, &journal(1))
        .iter()
        .filter(|entry| matches!(entry.record, Record::DestIdentity { .. }))
        .count();
    assert_eq!(recorded, whole);
}

/// A copy whose line cannot be written is called off before it holds anything.
#[test]
fn a_copy_the_journal_cannot_name_is_called_off() {
    for request in [
        copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
    ] {
        let mut fake = fixture_move_cross();
        let before = contents_under(&fake, "C:");
        fake.fail_copy_line();
        let Err(RunError::Stopped(outcome)) =
            do_run(&mut fake, &request, &skip_decisions(), &journal(1))
        else {
            panic!("a dead journal stops the job");
        };
        assert!(!outcome.cancelled && !outcome.failed.is_empty());
        assert_eq!(contents_under(&fake, "C:"), before);
        assert!(!present(&fake, "D:/dst/f1.txt") && !present(&fake, "D:/dst/f2.txt"));
        assert_eq!(fake.holds_active(), 0);
    }
}

/// The copy never said which file it wrote to. Its content is compared then, and the
/// journal gets the identity from the file that was compared.
#[test]
fn a_copy_that_was_not_named_is_named_afterwards() {
    for request in [
        copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
    ] {
        let mut fake = fixture_move_cross();
        let before = contents_under(&fake, "C:");
        fake.leave_copies_unnamed();
        let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it runs");
        assert!(outcome.completed, "{outcome:?}");
        let copy = info_of(&fake.tree(), "D:/dst/f1.txt").identity;
        assert!(
            journal_records(&mut fake, &journal(1)).iter().any(
                |entry| matches!(entry.record, Record::DestIdentity { step: 0, identity } if Some(identity) == copy)
            )
        );
        assert!(undo_to(&mut fake, 1, 2).completed);
        assert_eq!(contents_under(&fake, "C:"), before);
    }
}

/// While a file is moved nobody else can write to it, and one that is being written to
/// already stays where it is. A plain copy asks for neither.
#[test]
fn a_source_is_held_while_it_is_moved() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let mut blocked = 0;
    for k in 1..=probe.calls() {
        let mut fake = fixture_move_cross();
        fake.mutate_at(k, |fake| {
            // Between the first byte of the copy and the last look at it.
            let begun = fake.contents(Path::new("D:/dst/f1.txt")).is_some();
            if begun {
                fake.overwrite_file("C:/src/f1.txt", EDIT.to_vec());
            }
        });
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        fake.disarm();
        blocked += fake.blocked_writes().len();
        assert_eq!(fake.holds_active(), 0);
    }
    assert!(blocked >= 6, "{blocked}");

    let mut fake = fixture_move_cross();
    fake.open_elsewhere("C:/src/f1.txt", true);
    let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it reports");
    assert!(!outcome.completed && outcome.failed.len() == 1);
    assert_eq!(outcome.sources_left, [PathBuf::from("C:/src/f1.txt")]);
    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha");
    assert!(!present(&fake, "D:/dst/f1.txt"));
    let copied = do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "D:/dst"),
        &skip_decisions(),
        &journal(2),
    );
    assert!(copied.expect("it copies").completed);
}

/// A step that failed says so in the journal, and recovery passes it on.
#[test]
fn a_failed_step_is_on_record() {
    let mut fake = fixture_move_cross();
    fake.open_elsewhere("C:/src/f1.txt", true);
    let request = move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it reports");
    fake.open_elsewhere("C:/src/f1.txt", false);
    let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
    assert!(
        matches!(&report.steps[0].state, StepState::Failed(reason) if reason.contains("in use")),
        "{:?}",
        report.steps[0]
    );
    assert_eq!(report.steps[0].verdict, StepVerdict::NotStarted);
    assert_eq!(report.steps[2].state, StepState::Completed);
    let outcome = resume(&mut fake, &skip_decisions()).expect("there is a plan");
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha");
}

/// A folder's own encryption or compression does not travel, and is not dropped quietly.
#[test]
fn a_folders_storage_setting_is_listed_as_lost() {
    for setting in [Attrs::ENCRYPTED, Attrs::COMPRESSED] {
        let mut fake = fixture_move_cross();
        fake.set_attrs("C:/src/empty", setting);
        let plan = Engine::new(&mut fake)
            .plan(&copy_req(&["C:/src/empty"], "D:/dst"))
            .expect("it plans");
        assert_eq!(plan.losses.len(), 1, "{:?}", plan.losses);
        assert_eq!(plan.losses[0].path, PathBuf::from("C:/src/empty"));
    }
}

/// A line is missing in the middle: what follows is not trusted.
#[test]
fn a_gap_in_the_journal_ends_it() {
    let mut fake = fixture_move_cross();
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    let mut lines = fake.journal_read(&journal(1)).expect("it reads");
    let (whole, end) = journal::parse_lines_checked(&lines);
    assert_eq!(
        (whole.len(), end),
        (lines.len(), journal::JournalEnd::Complete)
    );
    lines.remove(3);
    let (prefix, end) = journal::parse_lines_checked(&lines);
    assert_eq!((prefix.len(), end), (3, journal::JournalEnd::TornTail));
}

/// Names that Windows takes for a device, whatever comes after the dot.
#[test]
fn a_device_name_is_no_name_for_a_folder() {
    let mut fake = fixture_copy();
    let mut plan = |name: &str| {
        Engine::new(&mut fake).plan(&Request::NewFolder {
            parent: PathBuf::from("C:/dst"),
            name: name.to_string(),
        })
    };
    for name in [
        "CON",
        "nul",
        "Aux.txt",
        "COM1",
        "lpt9.tar.gz",
        "COM²",
        "prn .x",
    ] {
        assert!(
            matches!(plan(name), Err(PlanError::NameNotAllowed(_))),
            "{name}"
        );
    }
    for name in ["CONSOLE", "COM", "COM10", "null", "my.con", "LPTx"] {
        assert!(plan(name).is_ok(), "{name}");
    }
}
