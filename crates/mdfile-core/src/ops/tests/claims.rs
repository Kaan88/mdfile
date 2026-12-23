//! What a finished job may say of itself: that a second copy exists, which journal speaks
//! for it, what it lost on the way and what the owner had chosen. Each test is a way the
//! engine once claimed more than it had looked at.

use super::evidence::{cut_worlds, keep_both, kept_reason, present, remove_by_hand, undo_to};
use super::*;
use crate::ops::fs::Reparse;
use crate::ops::journal::JournalWriter;
use crate::ops::recover::{RecoverError, reconcile};

/// Resume journal `from` into journal `to` with `decisions`, taking what is complete.
fn go_on(fake: &mut FakeFs, from: usize, to: usize, decisions: &Decisions) -> Outcome {
    let report = reconcile(fake, &journal(from)).expect("there is a job to go on with");
    Engine::new(fake)
        .resume(
            &report,
            &journal(to),
            decisions,
            true,
            t0(),
            &mut run::RunAll,
        )
        .expect("the resume reports")
}

fn per_destination(answers: &[(&str, ConflictChoice)]) -> Decisions {
    Decisions {
        default: None,
        per_destination: answers
            .iter()
            .map(|(path, choice)| (PathBuf::from(path), *choice))
            .collect(),
        ..Decisions::default()
    }
}

/// The original was deleted and its folder is a junction to the copies now. What answers
/// at the original's path is the copy itself, with or without identities to tell.
#[test]
fn undoing_a_copy_keeps_it_when_the_original_only_leads_to_it() {
    for (fixture, volume) in [
        (fixture_move_cross as fn() -> FakeFs, "D:"),
        (fixture_opaque, "N:"),
        (fixture_fat_stick, "N:"),
    ] {
        let mut fake = fixture();
        let copies = format!("{volume}/dst/src");
        let request = copy_req(&["C:/src"], &format!("{volume}/dst"));
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
        let before = contents_under(&fake, &copies);
        assert!(!before.is_empty());
        fake.link_over("C:/src", &copies);
        let undone = undo_to(&mut fake, 1, 2);
        assert!(!undone.completed, "{undone:?}");
        assert_eq!(contents_under(&fake, &copies), before, "{volume}");
        assert!(
            kept_reason(&undone, &format!("{copies}/f1.txt"))
                .is_some_and(|reason| reason.contains("leads back")),
            "{undone:?}"
        );
    }
}

/// A link, or a file that has nothing to do with it, took the original's name.
#[test]
fn undoing_a_copy_keeps_it_when_something_else_has_the_originals_name() {
    for link in [true, false] {
        let mut fake = fixture_move_cross();
        let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
        remove_by_hand(&mut fake, "C:/src/f1.txt");
        fake.write_file("C:/src/f1.txt", b"something else".to_vec());
        if link {
            fake.set_reparse("C:/src/f1.txt", Reparse::Symlink);
        }
        let undone = undo_to(&mut fake, 1, 2);
        assert!(!undone.completed && undone.restored == 1, "{undone:?}");
        assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha");
        assert!(
            kept_reason(&undone, "D:/dst/f1.txt")
                .is_some_and(|reason| reason.contains("replaced") && !reason.contains("gone")),
            "{undone:?}"
        );
        assert!(!present(&fake, "D:/dst/f2.txt"));
    }
}

/// The owner worked in the original with a program that saves by putting a new file in its
/// place, or on a volume that has nothing to tell files apart by. The copy stays, and nobody
/// is told that a file is gone that is plainly there.
#[test]
fn undoing_a_copy_does_not_call_a_file_gone_that_was_saved_anew() {
    let mut saved = fixture_move_cross();
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    do_run(&mut saved, &request, &skip_decisions(), &journal(1)).expect("it copies");
    let times = saved
        .stat(Path::new("C:/src/f1.txt"))
        .expect("it is there")
        .times;
    saved.replace_file("C:/src/f1.txt", b"saved anew".to_vec());
    saved.set_times("C:/src/f1.txt", times);

    let mut edited = fixture_opaque();
    edited.create_dir("C:/dst");
    let request = copy_req(&["N:/remote.txt"], "C:/dst");
    do_run(&mut edited, &request, &skip_decisions(), &journal(1)).expect("it copies");
    edited.overwrite_file("N:/remote.txt", b"worked in since".to_vec());

    for (mut fake, copy, content) in [
        (saved, "D:/dst/f1.txt", &b"alpha"[..]),
        (edited, "C:/dst/remote.txt", b"far"),
    ] {
        let undone = undo_to(&mut fake, 1, 2);
        assert_eq!(undone.restored, 0, "{undone:?}");
        assert_eq!(contents_at(&fake, copy), content);
        let reason = kept_reason(&undone, copy).expect("a reason");
        assert!(
            reason.contains("saved anew") && !reason.contains("gone"),
            "{reason}"
        );
    }
}

/// Some file systems give a new file the number of one that was deleted. The date of its
/// creation tells them apart.
#[test]
fn undoing_a_copy_is_not_taken_in_by_a_number_that_came_back() {
    let mut fake = fixture_move_cross();
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    fake.overwrite_file("C:/src/f1.txt", b"a new file".to_vec());
    fake.set_times(
        "C:/src/f1.txt",
        Times {
            created: 90_000,
            modified: 90_000,
        },
    );
    let undone = undo_to(&mut fake, 1, 2);
    assert_eq!(undone.restored, 0, "{undone:?}");
    assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha");
}

/// The original is still the original after the owner worked in it, and a file put back in
/// its place with the same content is as good.
#[test]
fn undoing_a_copy_goes_by_the_file_or_by_its_content() {
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    let copied = || {
        let mut fake = fixture_move_cross();
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
        fake
    };
    let mut edited = copied();
    edited.overwrite_file("C:/src/f1.txt", b"worked in since".to_vec());
    let mut put_back = copied();
    put_back.replace_file("C:/src/f1.txt", b"alpha".to_vec());
    for mut fake in [edited, put_back] {
        assert!(undo_to(&mut fake, 1, 2).completed);
        assert!(!present(&fake, "D:/dst/f1.txt"));
        assert!(present(&fake, "C:/src/f1.txt"));
        assert_eq!(fake.holds_active(), 0);
    }
}

/// The same for a move that was cut, with the destination folder a junction to the
/// sources now. Going on or going back, no last file goes.
#[test]
fn a_cut_move_never_takes_a_source_for_its_own_copy() {
    let request = move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
    let worlds = || {
        cut_worlds(
            fixture_move_cross,
            &request,
            &skip_decisions(),
            FakeFs::kill_at,
        )
    };
    let mut checked = 0;
    for undo_it in [false, true] {
        for (k, mut fake) in worlds() {
            if !present(&fake, "C:/src/f1.txt") || !present(&fake, "D:/dst/f1.txt") {
                continue;
            }
            checked += 1;
            fake.link_over("D:/dst", "C:/src");
            let before = contents_under(&fake, "C:");
            if undo_it {
                let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
            } else if reconcile(&mut fake, &journal(1)).is_ok() {
                let outcome = go_on(&mut fake, 1, 2, &skip_decisions());
                assert!(!outcome.completed, "k={k}: {outcome:?}");
            }
            assert_eq!(contents_under(&fake, "C:"), before, "k={k} undo={undo_it}");
            assert_eq!(fake.holds_active(), 0);
        }
    }
    assert!(checked > 6, "{checked}");
}

/// Resuming a copy whose folder leads back to the source does not call it done, with or
/// without identities to tell.
#[test]
fn a_source_seen_through_a_link_is_no_finished_copy() {
    for (fixture, from, to) in [
        (
            fixture_move_cross as fn() -> FakeFs,
            "C:/src/f1.txt",
            "D:/dst",
        ),
        (fixture_opaque, "N:/remote.txt", "C:/dst"),
    ] {
        let mut fake = fixture();
        fake.create_dir_all(to);
        let request = copy_req(&[from], to);
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
        let folder = from.rsplit_once('/').expect("a folder").0;
        fake.link_over(to, folder);
        let before = fake.tree();
        let outcome = go_on(&mut fake, 1, 2, &skip_decisions());
        assert!(!outcome.completed, "{from}: {outcome:?}");
        assert_eq!(fake.tree(), before);
    }
}

/// A file of a volume without identities was copied and the job cut in the middle. The
/// source is gone and its folder leads to the unfinished copy, the only thing left of it.
#[test]
fn an_unfinished_copy_is_not_cleared_away_for_itself() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_opaque();
        fake.create_dir("C:/dst");
        fake.write_file("N:/big/file.bin", vec![7; 200_000]);
        fake
    }
    let request = copy_req(&["N:/big/file.bin"], "C:/dst");
    let mut probe = fixture();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("it copies");
    let cut = (1..probe.calls()).find_map(|k| {
        let mut fake = fixture();
        fake.kill_mid_copy_at(k);
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        fake.disarm();
        (fake
            .contents(Path::new("C:/dst/file.bin"))
            .map(|half| half.len())
            == Some(100_000))
        .then_some(fake)
    });
    let mut fake = cut.expect("a cut in the middle of the file");
    fake.link_over("N:/big", "C:/dst");
    let outcome = go_on(&mut fake, 1, 2, &skip_decisions());
    assert!(!outcome.completed, "{outcome:?}");
    assert_eq!(contents_at(&fake, "C:/dst/file.bin").len(), 100_000);
}

/// A resume died before the old journal handed over to its own. The job went on in a third
/// one: the one in between never comes to count, neither for a resume nor for an undo.
#[test]
fn an_abandoned_journal_stays_dead() {
    for request in [
        move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
        copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
    ] {
        let worlds = || {
            cut_worlds(
                fixture_move_cross,
                &request,
                &skip_decisions(),
                FakeFs::kill_at,
            )
        };
        let mut abandoned = 0;
        for k in (0..worlds().len()).step_by(3) {
            let world = || worlds().swap_remove(k).1;
            let mut probe = world();
            let begun = probe.calls();
            if reconcile(&mut probe, &journal(1)).is_err() {
                continue;
            }
            go_on(&mut probe, 1, 2, &skip_decisions());
            for later in begun + 1..probe.calls() {
                let mut fake = world();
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
                if fake.journal_read(&journal(2)).is_err()
                    || reconcile(&mut fake, &journal(1)).is_err()
                {
                    continue;
                }
                abandoned += 1;
                let context = format!("{request:?} k={k} later={later}");
                let tree = tree_without_journal(&fake.tree());
                // The first one counts: an undo of the second would do half the work.
                if !journal_records(&mut fake, &journal(2)).is_empty() {
                    let refused = undo::undo(&mut fake, &journal(2), &journal(8), t0());
                    assert!(
                        matches!(
                            refused,
                            Err(UndoError::NeverTookOver(_) | UndoError::NothingToUndo(_))
                        ),
                        "{context}: {refused:?}"
                    );
                    assert_eq!(tree_without_journal(&fake.tree()), tree, "{context}");
                }
                go_on(&mut fake, 1, 3, &skip_decisions());
                let dead = |fake: &mut FakeFs| {
                    let found = reconcile(fake, &journal(2));
                    assert!(
                        matches!(
                            found,
                            Err(RecoverError::NoJournal | RecoverError::TakenOver { .. })
                        ),
                        "{context}: {found:?}"
                    );
                    let refused = undo::undo(fake, &journal(2), &journal(9), t0());
                    assert!(refused.is_err(), "{context}: {refused:?}");
                };
                dead(&mut fake);
                assert!(undo_to(&mut fake, 3, 4).kept.len() < 3, "{context}");
                dead(&mut fake);
            }
        }
        assert!(abandoned > 5, "{abandoned}");
    }
}

/// A share that keeps no attributes says nothing about it. A copy to it does.
#[test]
fn a_copy_says_which_attributes_it_lost() {
    let marks = Attrs::HIDDEN.union(Attrs::READONLY);
    let mut fake = fixture_move_cross();
    fake.set_attrs("C:/src/sub/s1.txt", marks);
    fake.set_attrs("C:/src/sub", Attrs::HIDDEN);
    fake.lose_attrs_on_copy("D:", marks);
    let request = copy_req(&["C:/src/sub"], "D:/dst");
    let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it copies");
    assert!(!outcome.completed);
    let lost = |path: &str, what: &str| {
        outcome
            .losses
            .iter()
            .any(|loss| norm(&loss.path.to_string_lossy()) == path && loss.reason.contains(what))
    };
    assert!(lost("D:/dst/sub/s1.txt", "hidden"), "{outcome:?}");
    assert!(lost("D:/dst/sub/s1.txt", "read-only"), "{outcome:?}");
    assert!(lost("D:/dst/sub", "hidden"), "{outcome:?}");
    let records = journal_records(&mut fake, &journal(1));
    let noted = records
        .iter()
        .filter(|entry| matches!(entry.record, Record::Lost { .. }))
        .count();
    assert_eq!(noted, outcome.losses.len());
}

/// Neither a cut nor the way back hides them.
#[test]
fn a_cut_or_an_undo_says_which_attributes_were_lost() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.set_attrs("C:/src/sub/s1.txt", Attrs::HIDDEN);
        fake.set_attrs("C:/src/sub", Attrs::HIDDEN);
        fake.lose_attrs_on_copy("D:", Attrs::HIDDEN);
        fake
    }
    let request = copy_req(&["C:/src/sub"], "D:/dst");
    for (k, mut fake) in cut_worlds(fixture, &request, &skip_decisions(), FakeFs::kill_at) {
        if reconcile(&mut fake, &journal(1)).is_err() {
            continue;
        }
        let outcome = go_on(&mut fake, 1, 2, &skip_decisions());
        for path in ["D:/dst/sub/s1.txt", "D:/dst/sub"] {
            assert!(
                outcome
                    .losses
                    .iter()
                    .any(|loss| norm(&loss.path.to_string_lossy()) == path),
                "k={k}: {path}: {outcome:?}"
            );
        }
    }

    let mut fake = fixture_move_cross();
    fake.set_attrs("C:/src/sub", Attrs::HIDDEN);
    do_run(
        &mut fake,
        &move_req(&["C:/src/sub"], "D:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("it moves");
    fake.lose_attrs_on_copy("C:", Attrs::HIDDEN);
    fake.lose_creation_on_copy("C:");
    let undone = undo_to(&mut fake, 1, 2);
    assert!(!undone.completed, "{undone:?}");
    for what in ["hidden", "creation date"] {
        assert!(
            undone.losses.iter().any(|loss| {
                norm(&loss.path.to_string_lossy()) == "C:/src/sub" && loss.reason.contains(what)
            }),
            "{what}: {undone:?}"
        );
    }
}

/// The answer died with the process. The journal has it.
#[test]
fn keep_both_needs_no_second_answer_after_a_cut() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
        fake
    }
    for request in [
        copy_req(&["C:/src/f2.txt", "C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f2.txt", "C:/src/f1.txt"], "D:/dst"),
    ] {
        for decisions in [Decisions::default(), skip_decisions()] {
            for (k, mut fake) in cut_worlds(fixture, &request, &keep_both(), FakeFs::kill_at) {
                if reconcile(&mut fake, &journal(1)).is_err() {
                    continue;
                }
                let outcome = go_on(&mut fake, 1, 2, &decisions);
                assert!(outcome.completed, "k={k}: {outcome:?}");
                assert_eq!(contents_at(&fake, "D:/dst/f1 (2).txt"), b"alpha", "k={k}");
                assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"the owner's own");
            }
        }
        // An answer about this very name is a new one.
        let mut worlds = cut_worlds(fixture, &request, &keep_both(), FakeFs::kill_at);
        let (_, mut fake) = worlds
            .drain(..)
            .find(|(_, fake)| {
                fake.journal_durable_line_count(&journal(1)) > 0
                    && fake.contents(Path::new("D:/dst/f2.txt")).is_none()
            })
            .expect("a cut before the first copy");
        let skip = per_destination(&[("D:/dst/f1.txt", ConflictChoice::Skip)]);
        let outcome = go_on(&mut fake, 1, 2, &skip);
        assert_eq!(outcome.skipped.len(), 1, "{outcome:?}");
        assert!(!present(&fake, "D:/dst/f1 (2).txt"));
    }
}

/// An undo that lost something and was cut. The one that finishes it says so too.
#[test]
fn a_cut_undo_forgets_no_loss() {
    let moved = || {
        let mut fake = fixture_move_cross();
        let request = move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
        fake.lose_creation_on_copy("C:");
        fake
    };
    let mut probe = moved();
    let begun = probe.calls();
    let whole = undo_to(&mut probe, 1, 2);
    assert_eq!(whole.losses.len(), 2, "{whole:?}");
    for k in begun + 1..probe.calls() - 1 {
        let mut fake = moved();
        fake.kill_at(k);
        let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
        fake.disarm();
        // Cut once more before it is finished.
        let again = fake.calls();
        fake.kill_at(again + 25);
        let _ = undo::undo(&mut fake, &journal(1), &journal(3), t0());
        fake.disarm();
        let undone = undo_to(&mut fake, 1, 4);
        let mut losses = undone.losses.clone();
        losses.sort_by(|one, other| one.path.cmp(&other.path));
        let mut wanted = whole.losses.clone();
        wanted.sort_by(|one, other| one.path.cmp(&other.path));
        assert_eq!(losses, wanted, "k={k}");
        assert!(!undone.completed, "k={k}");
    }
}

/// Two selected files of one name, and that name is taken. Each gets a free name of its
/// own, whether the answer was given for all or for the one name there is to answer for.
#[test]
fn keeping_both_of_two_files_with_one_name_keeps_all_three() {
    fn fixture() -> FakeFs {
        let mut fake = interrupted::fixture_same_names();
        fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
        fake
    }
    let named = per_destination(&[("D:/dst/f1.txt", ConflictChoice::KeepBoth)]);
    let sources = ["C:/src/f1.txt", "C:/src2/f1.txt"];
    for decisions in [keep_both(), named] {
        for request in [copy_req(&sources, "D:/dst"), move_req(&sources, "D:/dst")] {
            let check = |fake: &FakeFs, context: &str| {
                for (path, content) in [
                    ("D:/dst/f1.txt", &b"the owner's own"[..]),
                    ("D:/dst/f1 (2).txt", b"alpha"),
                    ("D:/dst/f1 (3).txt", b"second"),
                ] {
                    assert_eq!(contents_at(fake, path), content, "{context}: {path}");
                }
            };
            let mut fake = fixture();
            let outcome = do_run(&mut fake, &request, &decisions, &journal(1)).expect("it runs");
            assert!(outcome.completed, "{outcome:?}");
            check(&fake, "whole");
            let undone = undo_to(&mut fake, 1, 2);
            assert!(undone.completed, "{undone:?}");
            assert_eq!(
                contents_under(&fake, "C:"),
                contents_under(&fixture(), "C:")
            );
            assert_eq!(
                contents_under(&fake, "D:"),
                contents_under(&fixture(), "D:")
            );
            for (k, mut fake) in cut_worlds(fixture, &request, &decisions, FakeFs::kill_at) {
                if reconcile(&mut fake, &journal(1)).is_err() {
                    continue;
                }
                let outcome = go_on(&mut fake, 1, 2, &Decisions::default());
                assert!(outcome.completed, "k={k}: {outcome:?}");
                check(&fake, &format!("k={k}"));
                assert!(undo_to(&mut fake, 2, 3).completed, "k={k}");
            }
        }
    }
}

/// The crash cut the journal exactly before the end of its last line. What takes it over
/// still gets a line of its own.
#[test]
fn a_journal_without_its_last_line_end_can_be_taken_over() {
    let request = copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
    for (k, mut fake) in cut_worlds(
        fixture_move_cross,
        &request,
        &skip_decisions(),
        FakeFs::kill_at,
    ) {
        if reconcile(&mut fake, &journal(1)).is_err() {
            continue;
        }
        fake.kill();
        fake.disarm();
        fake.cut_line_end("J:/ops/1.journal");
        let Ok(report) = reconcile(&mut fake, &journal(1)) else {
            continue;
        };
        Engine::new(&mut fake)
            .resume(
                &report,
                &journal(2),
                &skip_decisions(),
                true,
                t0(),
                &mut run::RunAll,
            )
            .expect("the resume reports");
        assert_eq!(
            reconcile(&mut fake, &journal(1)).unwrap_err(),
            RecoverError::TakenOver {
                by: journal(2),
                undo: false
            },
            "k={k}"
        );
    }
}

/// A player has the fresh copy open and does not let it be deleted. Nobody wants to: the
/// source goes, and the copy is only held against changes.
#[test]
fn a_program_that_reads_the_copy_does_not_stop_the_move() {
    let request = move_req(&["C:/src/f1.txt"], "D:/dst");
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("it moves");
    let mut read = 0;
    for k in 1..probe.calls() {
        let mut fake = fixture_move_cross();
        fake.mutate_at(k, |fake| {
            if present(fake, "D:/dst/f1.txt") {
                fake.read_elsewhere("D:/dst/f1.txt");
            }
        });
        let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it runs");
        assert!(outcome.completed, "k={k}: {outcome:?}");
        read += usize::from(fake.hold(Path::new("D:/dst/f1.txt")).is_err());
    }
    assert!(read > 3, "{read}");
}

/// The answer was for every name, and the one it was needed for came up only while running:
/// the second of two files with one name. That is on record as well.
#[test]
fn an_answer_for_all_names_survives_a_cut() {
    let sources = ["C:/src/f1.txt", "C:/src2/f1.txt"];
    for request in [copy_req(&sources, "D:/dst"), move_req(&sources, "D:/dst")] {
        for (k, mut fake) in cut_worlds(
            interrupted::fixture_same_names,
            &request,
            &keep_both(),
            FakeFs::kill_at,
        ) {
            if reconcile(&mut fake, &journal(1)).is_err() {
                continue;
            }
            let outcome = go_on(&mut fake, 1, 2, &Decisions::default());
            assert!(outcome.completed, "k={k}: {outcome:?}");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha", "k={k}");
            assert_eq!(contents_at(&fake, "D:/dst/f1 (2).txt"), b"second", "k={k}");
        }
        // Told something else for all of them, a resume does that.
        let (_, mut fake) = cut_worlds(
            interrupted::fixture_same_names,
            &request,
            &keep_both(),
            FakeFs::kill_at,
        )
        .into_iter()
        .find(|(_, fake)| present(fake, "D:/dst/f1.txt"))
        .expect("a cut after the first copy");
        let outcome = go_on(&mut fake, 1, 2, &skip_decisions());
        assert_eq!(outcome.skipped.len(), 1, "{outcome:?}");
    }
}

/// The line that hands the job to the second journal lost its line end in the crash, so the
/// first one still counted and a third went on from it. Ending that line for the next one
/// must not complete it.
#[test]
fn a_hand_over_that_was_cut_is_not_completed_by_the_next() {
    let request = move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst");
    let mut checked = 0;
    for (k, mut fake) in cut_worlds(
        fixture_move_cross,
        &request,
        &skip_decisions(),
        FakeFs::kill_at,
    ) {
        if reconcile(&mut fake, &journal(1)).is_err() {
            continue;
        }
        go_on(&mut fake, 1, 2, &skip_decisions());
        fake.kill();
        fake.disarm();
        fake.cut_line_end("J:/ops/1.journal");
        go_on(&mut fake, 1, 3, &skip_decisions());
        checked += 1;
        let found = reconcile(&mut fake, &journal(2));
        assert!(
            matches!(
                found,
                Err(RecoverError::NoJournal | RecoverError::TakenOver { .. })
            ),
            "k={k}: {found:?}"
        );
        let refused = undo::undo(&mut fake, &journal(2), &journal(9), t0());
        assert!(refused.is_err(), "k={k}: {refused:?}");
        assert!(undo_to(&mut fake, 3, 4).kept.len() < 3, "k={k}");
    }
    assert!(checked > 5, "{checked}");
}

/// The owner first wanted both files, and at the resume to leave this one out. That is the
/// answer that holds, also when that resume is cut and the next one is told nothing.
#[test]
fn the_latest_answer_about_a_name_survives_a_cut() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
        fake
    }
    let skip = per_destination(&[("D:/dst/f1.txt", ConflictChoice::Skip)]);
    let both = per_destination(&[("D:/dst/f1.txt", ConflictChoice::KeepBoth)]);
    for request in [
        copy_req(&["C:/src/f2.txt", "C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f2.txt", "C:/src/f1.txt"], "D:/dst"),
    ] {
        let world = || {
            cut_worlds(fixture, &request, &keep_both(), FakeFs::kill_at)
                .into_iter()
                .find(|(_, fake)| {
                    fake.journal_durable_line_count(&journal(1)) > 0
                        && !present(fake, "D:/dst/f2.txt")
                })
                .expect("a cut before the first copy")
                .1
        };
        // And back to keeping both, at a third go.
        for (last, moved) in [(Decisions::default(), false), (both.clone(), true)] {
            let mut probe = world();
            let begun = probe.calls();
            go_on(&mut probe, 1, 2, &skip);
            let mut checked = 0;
            for later in begun + 1..probe.calls() {
                let mut fake = world();
                fake.kill_at(later);
                if let Ok(report) = reconcile(&mut fake, &journal(1)) {
                    let _ = Engine::new(&mut fake).resume(
                        &report,
                        &journal(2),
                        &skip,
                        true,
                        t0(),
                        &mut run::RunAll,
                    );
                }
                fake.disarm();
                if reconcile(&mut fake, &journal(2)).is_err() {
                    continue;
                }
                let answered = journal_records(&mut fake, &journal(2))
                    .iter()
                    .any(|entry| matches!(entry.record, Record::LeftOut { step: Some(_), .. }));
                if moved && answered {
                    // The step was left out already, and that stands.
                    continue;
                }
                checked += 1;
                let outcome = go_on(&mut fake, 2, 3, &last);
                assert_eq!(
                    outcome.skipped.len(),
                    usize::from(!moved),
                    "later={later}: {outcome:?}"
                );
                assert_eq!(present(&fake, "D:/dst/f1 (2).txt"), moved, "later={later}");
                assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"the owner's own");
                assert!(present(&fake, "D:/dst/f2.txt"));
                if !moved {
                    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha");
                }
            }
            assert!(checked > 3, "{checked}");
        }
    }
}

/// An answer about one name that is only taken once the job runs, by the first of two files
/// that have it. It comes before the answer for all of them, after a cut too.
#[test]
fn an_answer_about_a_name_taken_later_survives_a_cut() {
    let sources = ["C:/src/f1.txt", "C:/src2/f1.txt"];
    let decisions = Decisions {
        default: Some(ConflictChoice::KeepBoth),
        ..per_destination(&[("D:/dst/f1.txt", ConflictChoice::Skip)])
    };
    for request in [copy_req(&sources, "D:/dst"), move_req(&sources, "D:/dst")] {
        for (k, mut fake) in cut_worlds(
            interrupted::fixture_same_names,
            &request,
            &decisions,
            FakeFs::kill_at,
        ) {
            if reconcile(&mut fake, &journal(1)).is_err() {
                continue;
            }
            let outcome = go_on(&mut fake, 1, 2, &Decisions::default());
            assert_eq!(outcome.skipped.len(), 1, "k={k}: {outcome:?}");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"alpha", "k={k}");
            assert!(!present(&fake, "D:/dst/f1 (2).txt"), "k={k}");
            assert_eq!(contents_at(&fake, "C:/src2/f1.txt"), b"second", "k={k}");
        }
    }
}

/// A move to a share that has no identities was taken back, and that was cut when the file
/// stood at its old place again. The destination folder is a junction to the old place now:
/// the file there is not an unfinished one beside its copy, it is all there is.
#[test]
fn a_file_that_is_back_is_not_cleared_away_for_itself() {
    let request = move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "N:/dst");
    let moved = || {
        let mut fake = fixture_opaque();
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
        fake
    };
    let mut probe = moved();
    let begun = probe.calls();
    undo_to(&mut probe, 1, 2);
    let mut checked = 0;
    for k in begun + 1..probe.calls() {
        let mut fake = moved();
        fake.kill_at(k);
        let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
        fake.disarm();
        if !present(&fake, "C:/src/f1.txt") || !present(&fake, "N:/dst/f1.txt") {
            continue;
        }
        checked += 1;
        fake.link_over("N:/dst", "C:/src");
        let before = contents_under(&fake, "C:");
        let _ = undo::undo(&mut fake, &journal(1), &journal(3), t0());
        assert_eq!(contents_under(&fake, "C:"), before, "k={k}");
        assert_eq!(fake.holds_active(), 0);
    }
    assert!(checked > 0, "{checked}");
}

/// The last thing between a file and its deletion asks for itself whether the copy is
/// another file, whoever calls it and whatever they looked at.
#[test]
fn a_file_is_never_deleted_on_the_strength_of_itself() {
    for (fixture, folder) in [
        (fixture_move_cross as fn() -> FakeFs, "C:/src"),
        (fixture_opaque, "N:"),
    ] {
        let mut fake = fixture();
        let file = if folder == "N:" {
            "N:/pack/inner/deep.txt"
        } else {
            "C:/src/f1.txt"
        };
        let (real, name) = file.rsplit_once('/').expect("a folder");
        let link = format!("{folder}/link");
        fake.create_dir(&link);
        fake.link_over(&link, real);
        let (file, seen) = (PathBuf::from(file), PathBuf::from(format!("{link}/{name}")));
        let before = fake.tree();
        let mut writer = JournalWriter::create(&mut fake, &journal(1), OpKind::Move, &[], &[])
            .expect("a journal");
        let expected = run::VerifiedSource {
            identity: fake.stat(&file).expect("it is there").identity,
            fingerprint: fake.fingerprint(&file).expect("it reads").0,
            kept_in: Some(run::VerifiedCopy::read(&mut fake, &seen).expect("it is there")),
        };
        let kept =
            run::delete_source_verified(&mut fake, &file, 0, &expected, None, &mut writer, t0());
        assert!(
            matches!(&kept, Err(run::DeleteSourceError::Failed(reason)) if reason.contains("same file")),
            "{kept:?}"
        );
        assert_eq!(
            tree_without_journal(&fake.tree()),
            tree_without_journal(&before)
        );
        assert_eq!(fake.holds_active(), 0);
    }
}

/// `f1.txt` is taken and gets a free name. The next free one is what another selected file
/// is called, and that file is as much a part of the job.
#[test]
fn a_free_name_is_not_one_that_a_later_file_is_to_have() {
    for other in ["f1 (2).txt", "F1 (2).TXT"] {
        let sources = ["C:/src/f1.txt".to_string(), format!("C:/src2/{other}")];
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        let fixture = || {
            let mut fake = fixture_move_cross();
            fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
            fake.write_file(sources[1], b"second".to_vec());
            fake
        };
        let named = per_destination(&[("D:/dst/f1.txt", ConflictChoice::KeepBoth)]);
        for request in [copy_req(&sources, "D:/dst"), move_req(&sources, "D:/dst")] {
            let mut fake = fixture();
            let outcome = do_run(&mut fake, &request, &named, &journal(1)).expect("it runs");
            assert!(outcome.completed, "{outcome:?}");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"the owner's own");
            assert_eq!(contents_at(&fake, "D:/dst/f1 (3).txt"), b"alpha");
            assert_eq!(contents_at(&fake, &format!("D:/dst/{other}")), b"second");
            let undone = undo_to(&mut fake, 1, 2);
            assert!(undone.completed, "{undone:?}");
            assert_eq!(
                contents_under(&fake, "C:"),
                contents_under(&fixture(), "C:")
            );
            assert_eq!(
                contents_under(&fake, "D:"),
                contents_under(&fixture(), "D:")
            );
        }
    }
}

/// Both files were to stay, and the free name was in the journal when the run was cut. The
/// owner says skip now: what is not finished is left out, and nothing of it stays.
#[test]
fn a_skip_after_a_cut_counts_for_a_name_that_was_settled() {
    fn fixture() -> FakeFs {
        let mut fake = fixture_move_cross();
        fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
        fake.write_file("C:/dst/f1.txt", b"the owner's own here".to_vec());
        fake
    }
    for (request, target) in [
        (
            copy_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
            "D:/dst",
        ),
        (
            move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "D:/dst"),
            "D:/dst",
        ),
        (
            move_req(&["C:/src/f1.txt", "C:/src/f2.txt"], "C:/dst"),
            "C:/dst",
        ),
    ] {
        let mut settled = 0;
        for cut in [FakeFs::kill_at, FakeFs::kill_mid_copy_at] {
            for (k, mut fake) in cut_worlds(fixture, &request, &keep_both(), cut) {
                let context = format!("k={k}: {request:?}");
                let Ok(found) = reconcile(&mut fake, &journal(1)) else {
                    continue;
                };
                let taken = format!("{target}/f1.txt");
                let free = format!("{target}/f1 (2).txt");
                let finished = matches!(
                    found.steps[0].verdict,
                    recover::StepVerdict::Completed | recover::StepVerdict::CompleteSurvivor
                );
                settled += usize::from(!found.retargets.is_empty() && !finished);
                let skip = per_destination(&[(&taken, ConflictChoice::Skip)]);
                let outcome = go_on(&mut fake, 1, 2, &skip);
                assert!(outcome.failed.is_empty(), "{context}: {outcome:?}");
                assert_eq!(present(&fake, &free), finished, "{context}: {outcome:?}");
                assert_eq!(outcome.skipped.len(), usize::from(!finished), "{context}");
                assert!(present(&fake, &format!("{target}/f2.txt")), "{context}");
                if !finished {
                    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha", "{context}");
                }
                // The next journal has the answer.
                let again = reconcile(&mut fake, &journal(2)).expect("it reads");
                assert_eq!(
                    matches!(again.steps[0].verdict, recover::StepVerdict::LeftOut { .. }),
                    !finished,
                    "{context}"
                );
                let undone = undo_to(&mut fake, 2, 3);
                assert!(undone.completed, "{context}: {undone:?}");
                for root in ["C:", "D:"] {
                    assert_eq!(
                        contents_under(&fake, root),
                        contents_under(&fixture(), root),
                        "{context}"
                    );
                }
            }
        }
        assert!(settled > 0, "{request:?}");
    }
}

/// Where files have no identity, a copy goes by its original's content. One that cannot be
/// read has not been replaced for all anyone knows.
#[test]
fn an_original_that_cannot_be_read_is_not_called_replaced() {
    let fixture = || {
        let mut fake = fixture_opaque();
        let request = copy_req(&["N:/remote.txt"], "N:/dst");
        let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        assert!(outcome.expect("it runs").completed);
        fake
    };
    let mut probe = fixture();
    let begin = probe.calls();
    assert!(undo_to(&mut probe, 1, 2).completed);
    let mut unread = 0;
    for n in begin + 1..=probe.calls() {
        let mut fake = fixture();
        fake.fail_at(n);
        let Ok(undone) = undo::undo(&mut fake, &journal(1), &journal(2), t0()) else {
            continue;
        };
        for (_, reason) in undone.kept_reasons() {
            assert!(
                !reason.contains("replaced") && !reason.contains("is gone"),
                "n={n}: {reason}"
            );
            unread += usize::from(reason.contains("it was copied from could not be read"));
        }
    }
    assert!(unread > 0, "the original was read at no call");
}
