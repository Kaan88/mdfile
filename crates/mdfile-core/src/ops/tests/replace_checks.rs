//! The single checks that replacing rests on, each with a test that only it can pass, and
//! what happens when a job is cut a second time after the owner thought better of it.

use super::replace::*;
use super::*;
use fake::LostRenames;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The first file in the tree whose name holds `part` and that is not in a bin.
fn find(fake: &FakeFs, part: &str) -> Option<String> {
    left_over(fake).into_iter().find(|path| path.contains(part))
}

/// The files under names that only a replacement gives.
fn left_over(fake: &FakeFs) -> Vec<String> {
    let ours = |path: &String| path.contains("~mdfile-") || path.contains("(replaced ");
    let paths = fake.tree().into_iter().map(|info| info.path);
    paths
        .filter(|path| ours(path) && !path.contains("$Recycle.Bin"))
        .collect()
}

fn old_of(target: &str) -> Vec<u8> {
    [OLD_1, &target.as_bytes()[..2]].concat()
}

fn text(path: &Path) -> String {
    norm(path.to_str().unwrap())
}

/// Run `request` once for every call of it, with `change` at work on the disk after that
/// call. `check` sees every run in which `change` found something to do.
fn at_every_call(
    request: &Request,
    change: impl Fn(&mut FakeFs) -> bool + Clone + 'static,
    mut check: impl FnMut(FakeFs, Outcome, &str),
) {
    let mut probe = fixture();
    run(&mut probe, request, 1);
    let mut changed = 0;
    for n in 1..=probe.calls() {
        let mut fake = fixture();
        let hit = Rc::new(Cell::new(false));
        let (seen, change) = (hit.clone(), change.clone());
        fake.mutate_at(n, move |fake| seen.set(change(fake)));
        let outcome = run(&mut fake, request, 1);
        fake.disarm();
        if hit.get() {
            changed += 1;
            check(fake, outcome, &format!("n={n}: {request:?}"));
        }
    }
    assert!(changed > 0, "nothing ever changed: {request:?}");
}

fn has_reason(outcome: &Outcome, part: &str) -> bool {
    let mut failed = outcome.failed.iter();
    failed.any(|failed| failed.reason.contains(part))
}

// ---- the checks -------------------------------------------------------------------

/// The copy has to hold what the source holds now, not what it held when it was read.
#[test]
fn a_source_that_changes_after_it_was_copied_replaces_nothing() {
    for request in &single_requests()[..2] {
        let mut caught = 0;
        at_every_call(
            request,
            |fake| {
                let whole = find(fake, "~mdfile-")
                    .is_some_and(|path| fake.contents(Path::new(&path)).unwrap() == b"alpha");
                fake.overwrite_file("C:/src/f1.txt", b"newer".to_vec());
                whole && fake.contents(Path::new("C:/src/f1.txt")).unwrap() == b"newer"
            },
            |fake, outcome, context| {
                assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"newer", "{context}");
                if has_reason(&outcome, "the source changed while it was copied") {
                    caught += 1;
                    assert_eq!(outcome.replaced, 0, "{context}: {outcome:?}");
                    let target = target_of(request);
                    assert_eq!(contents_at(&fake, &target), old_of(&target), "{context}");
                    // The source does not have what is in the copy, so nobody deletes it.
                    for path in left_over(&fake) {
                        assert!(
                            outcome.uncertain.iter().any(|named| text(named) == path),
                            "{context}: {outcome:?}"
                        );
                    }
                }
            },
        );
        assert!(caught > 0, "{request:?}");
    }
}

/// Someone works in the copy at its temporary name: it is not the new file any more, and it
/// is not mdfile's to delete either.
#[test]
fn a_new_copy_that_was_worked_in_is_neither_used_nor_deleted() {
    for request in &single_requests()[..2] {
        let mut caught = 0;
        at_every_call(
            request,
            |fake| match find(fake, "~mdfile-") {
                Some(path) if fake.contents(Path::new(&path)).unwrap() == b"alpha" => {
                    fake.overwrite_file(&path, b"work".to_vec());
                    fake.contents(Path::new(&path)).unwrap() == b"work"
                }
                _ => false,
            },
            |fake, outcome, context| {
                let at = files(&fake).into_iter().find(|(_, kept)| kept == b"work");
                let (at, _) = at.unwrap_or_else(|| panic!("{context}: the work is gone"));
                if has_reason(
                    &outcome,
                    "the new copy changed before it could take its name",
                ) {
                    caught += 1;
                    assert!(at.contains("~mdfile-"), "{context}: it is at {at}");
                    assert_eq!(outcome.replaced, 0, "{context}: {outcome:?}");
                }
                if at.contains("~mdfile-") {
                    let named = |path: &PathBuf| text(path) == at;
                    assert!(
                        outcome.uncertain.iter().any(named),
                        "{context}: {outcome:?}"
                    );
                }
            },
        );
        assert!(caught > 0, "{request:?}");
    }
}

/// Between the look at a cut job and the answer the file with the name was changed.
#[test]
fn a_later_replace_wants_the_file_that_was_seen() {
    type Change = fn(&mut FakeFs, &str);
    let changes: [(&str, Change); 2] = [
        ("edited", |fake, path| {
            fake.overwrite_file(path, b"a day of work".to_vec());
        }),
        ("another", |fake, path| {
            fake.replace_file(path, b"a stranger".to_vec());
        }),
    ];
    for request in [
        copy_req(&["C:/src/f1.txt"], "D:/dst"),
        copy_req(&["C:/src/f1.txt"], "N:/dst"),
        move_req(&["C:/src/f1.txt"], "C:/dst"),
    ] {
        let target = target_of(&request);
        for (name, change) in changes {
            for before_the_look in [true, false] {
                for answer in [
                    replace(),
                    per_destination(&[(&target, ConflictChoice::Replace)]),
                ] {
                    let context =
                        format!("{name} before={before_the_look} {answer:?}: {request:?}");
                    let mut fake = just_begun(&request);
                    fake.set_attrs(&target, Attrs::default());
                    if before_the_look {
                        change(&mut fake, &target);
                    }
                    let found = recover::reconcile(&mut fake, &journal(1)).unwrap();
                    if !before_the_look {
                        change(&mut fake, &target);
                    }
                    let before = files(&fake);
                    let outcome = Engine::new(&mut fake)
                        .resume(&found, &journal(2), &answer, true, t0(), &mut run::RunAll)
                        .unwrap();
                    assert_eq!(outcome.replaced, 0, "{context}: {outcome:?}");
                    assert!(!outcome.completed, "{context}: {outcome:?}");
                    assert_eq!(files(&fake), before, "{context}: {outcome:?}");
                }
            }
        }
    }
}

/// A job that was to keep both, cut as soon as there is one to go on with.
fn just_begun(request: &Request) -> FakeFs {
    (1..)
        .map(|n| cut_world(request, &keeping_both(), n))
        .find_map(|mut fake| {
            recover::reconcile(&mut fake, &journal(1)).ok()?;
            Some(fake)
        })
        .expect("a journal")
}

/// A journal of an older version does not say what the file was like, and one name may never
/// have been asked about: then nobody can tell that this is the file the owner means.
#[test]
fn a_later_replace_is_refused_when_nobody_noted_the_file() {
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    for noted in [true, false] {
        for answer in [
            replace(),
            per_destination(&[("D:/dst/f1.txt", ConflictChoice::Replace)]),
        ] {
            let mut fake = just_begun(&request);
            let mut found = recover::reconcile(&mut fake, &journal(1)).unwrap();
            for taken in found.taken.values_mut() {
                assert!(taken.seen.is_some());
                taken.seen = taken.seen.filter(|_| noted);
            }
            let before = files(&fake);
            let outcome = Engine::new(&mut fake)
                .resume(&found, &journal(2), &answer, true, t0(), &mut run::RunAll)
                .unwrap();
            assert_eq!(outcome.replaced, usize::from(noted), "{outcome:?}");
            if !noted {
                assert_eq!(files(&fake), before);
                assert_eq!(outcome.skipped.len(), 1, "{outcome:?}");
            }
        }
    }
}

/// Where files have no identity, a backup is known by its size and its date.
#[test]
fn another_file_at_the_backups_name_is_not_taken_for_the_old_one() {
    let request = copy_req(&["C:/src/f1.txt"], "N:/dst");
    let changes: [(&str, &[u8]); 2] = [("the date", b"the new f1N:"), ("the size", b"longer")];
    for (what, content) in changes {
        let mut fake = fixture();
        let outcome = run(&mut fake, &request, 1);
        let backup = text(&outcome.backups[0].path);
        let times = info_of(&fake.tree(), &backup).times;
        fake.set_attrs(&backup, Attrs::default());
        fake.replace_file(&backup, content.to_vec());
        if what == "the size" {
            fake.set_times(&backup, times);
        } else {
            assert_eq!(content.len(), old_of("N:/").len());
        }
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(!undone.completed, "{what}: {undone:?}");
        assert_eq!(contents_at(&fake, &backup), content, "{what}: {undone:?}");
        assert!(fake.stat(Path::new("N:/dst/f1.txt")).is_err(), "{what}");
    }
}

/// A backup that someone has worked in is not thrown away.
#[test]
fn a_backup_that_was_worked_in_does_not_go_to_the_bin() {
    for request in single_requests() {
        let mut first = None;
        at_every_call(
            &request,
            |fake| match find(fake, "(replaced ") {
                Some(path) => {
                    fake.set_attrs(&path, Attrs::default());
                    fake.overwrite_file(&path, b"work".to_vec());
                    true
                }
                None => false,
            },
            |fake, outcome, context| {
                let at = files(&fake).into_iter().find(|(_, kept)| kept == b"work");
                let (at, _) = at.unwrap_or_else(|| panic!("{context}: the work is gone"));
                if !at.contains("$Recycle.Bin") {
                    assert!(!outcome.completed, "{context}: {outcome:?}");
                }
                // The last look is just before the bin gets it, so the earlier ones count.
                let kept = !at.contains("$Recycle.Bin");
                first.get_or_insert(kept);
                if at.contains("(replaced ") {
                    let named = |backup: &run::Backup| text(&backup.path) == at;
                    assert!(outcome.backups.iter().any(named), "{context}: {outcome:?}");
                }
            },
        );
        assert_eq!(first, Some(true), "{request:?}");

        // As sharp as it gets: worked in once the new file has its name.
        let (mut kept, target) = (0, target_of(&request));
        at_every_call(
            &request,
            move |fake| match find(fake, "(replaced ") {
                Some(path) if fake.contents(Path::new(&target)).as_deref() == Some(b"alpha") => {
                    fake.set_attrs(&path, Attrs::default());
                    fake.overwrite_file(&path, b"work".to_vec());
                    true
                }
                _ => false,
            },
            |fake, outcome, context| {
                assert_eq!(outcome.replaced, 1, "{context}: {outcome:?}");
                if outcome.recycled == 0 {
                    kept += 1;
                    let backup = text(&outcome.backups[0].path);
                    assert_eq!(contents_at(&fake, &backup), b"work", "{context}");
                    assert!(
                        outcome.backups[0].reason.contains("changed"),
                        "{context}: {outcome:?}"
                    );
                }
            },
        );
        assert!(kept > 1, "{request:?}");
    }
}

/// Once the new file is not where it should be, the old one is the better of the two.
#[test]
fn a_backup_stays_when_the_new_file_is_not_there() {
    for request in single_requests() {
        let mut kept = 0;
        let target = target_of(&request);
        let path = target.clone();
        at_every_call(
            &request,
            move |fake| {
                let there = fake.contents(Path::new(&path)).as_deref() == Some(b"alpha");
                there
                    && find(fake, "(replaced ").is_some()
                    && fake
                        .rename_noreplace(Path::new(&path), Path::new("C:/taken away.txt"))
                        .or_else(|_| {
                            fake.rename_noreplace(Path::new(&path), Path::new("D:/taken away.txt"))
                        })
                        .is_ok()
            },
            |fake, outcome, context| {
                if outcome.recycled == 0 {
                    kept += 1;
                    let [backup] = &outcome.backups[..] else {
                        panic!("{context}: {outcome:?}");
                    };
                    assert_eq!(contents_at(&fake, &text(&backup.path)), old_of(&target));
                }
            },
        );
        assert!(kept > 0, "{request:?}");
    }
}

/// The drive goes away in the middle: whatever is left on it is named.
#[test]
fn what_is_left_on_a_drive_that_went_away_is_named() {
    for request in &single_requests()[..2] {
        let mut probe = fixture();
        run(&mut probe, request, 1);
        let mut left = 0;
        for n in 1..=probe.calls() {
            let context = format!("n={n}: {request:?}");
            let mut fake = fixture();
            let gone = Rc::new(RefCell::new(None));
            let slot = gone.clone();
            fake.mutate_at(n, move |fake| {
                *slot.borrow_mut() = Some(fake.unplug("D:"));
            });
            let outcome = match do_run(&mut fake, request, &replace(), &journal(1)) {
                Ok(outcome) => outcome,
                Err(RunError::Stopped(outcome)) => *outcome,
                Err(_) => continue,
            };
            fake.disarm();
            // Nor does a look at the journal with the drive away take it for cleared up.
            if let Ok(found) = recover::reconcile(&mut fake, &journal(1)) {
                for path in &outcome.uncertain {
                    assert!(
                        found.uncertain.iter().any(|(named, _)| named == path),
                        "{context}: {path:?} is not among {:?}",
                        found.uncertain
                    );
                }
            }
            // An undo with the drive away does not say that all is well.
            let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0());
            fake.plug_in(gone.borrow_mut().take().unwrap());
            for path in left_over(&fake) {
                left += 1;
                let mut backups = outcome.backups.iter().map(|backup| &backup.path);
                assert!(
                    backups.any(|backup| text(backup) == path)
                        || outcome.uncertain.iter().any(|named| text(named) == path),
                    "{context}: {path} is not named: {outcome:?}"
                );
                assert!(
                    !undone.as_ref().unwrap().completed,
                    "{context}: {path} is there and the undo says {undone:?}"
                );
            }
        }
        assert!(left > 0, "{request:?}");
    }
}

// ---- answers and cuts --------------------------------------------------------------

/// While the old file was aside someone took its name. The owner then wants to keep both:
/// the old one cannot have its name back, and nothing is thrown away.
#[test]
fn keeping_both_after_a_cut_bins_nothing() {
    for request in single_requests() {
        let target = target_of(&request);
        let both = per_destination(&[(&target, ConflictChoice::KeepBoth)]);
        let beside = target.replace("f1.txt", "f1 (2).txt");
        let mut seen = 0;
        for n in 1..=calls_of(&request, &replace()) {
            let world = || {
                let mut fake = cut_world(&request, &replace(), n);
                let free = fake.stat(Path::new(&target)).is_err();
                free.then(|| {
                    fake.write_file(&target, b"a stranger".to_vec());
                    fake
                })
            };
            let check = |fake: &mut FakeFs, outcome: &Outcome, context: &str| {
                assert_eq!(
                    (outcome.replaced, outcome.recycled),
                    (0, 0),
                    "{context}: {outcome:?}"
                );
                assert!(
                    !outcome.completed && outcome.failed.is_empty(),
                    "{context}: {outcome:?}"
                );
                let [backup] = &outcome.backups[..] else {
                    panic!("{context}: {outcome:?}");
                };
                assert_eq!(contents_at(fake, &text(&backup.path)), old_of(&target));
                assert_eq!(contents_at(fake, &target), b"a stranger", "{context}");
                assert_eq!(contents_at(fake, &beside), b"alpha", "{context}");
                assert!(fake.in_the_bin(&target[..2]).is_empty(), "{context}");
            };
            let Some(mut fake) = world() else {
                continue;
            };
            seen += 1;
            let begin = fake.calls();
            let context = format!("n={n}: {request:?}");
            let outcome = resumed(&mut fake, 1, 2, &both).unwrap();
            let end = fake.calls();
            check(&mut fake, &outcome, &context);
            assert_all_there(&mut fake, &context);

            // The same when that is cut and gone on with.
            for second in begin + 1..=end {
                let context = format!("{context} second={second}");
                let mut fake = world().unwrap();
                let from = cut_resume(&mut fake, second, &both);
                let answer = if from == 1 {
                    both.clone()
                } else {
                    Decisions::default()
                };
                let outcome = resumed(&mut fake, from, 3, &answer).unwrap();
                let context = format!("{context} from={from}");
                check(&mut fake, &outcome, &context);
            }
        }
        assert!(seen > 0, "{request:?}");
    }
}

/// The name that the new file was to have beside the other one goes too, and the old one's is
/// free again: both are looked at anew, by every run that goes on.
#[test]
fn names_for_both_are_looked_at_again_after_every_cut() {
    for request in single_requests() {
        let target = target_of(&request);
        let both = per_destination(&[(&target, ConflictChoice::KeepBoth)]);
        let name = |n: usize| target.replace("f1.txt", &format!("f1 ({n}).txt"));
        let mut seen = 0;
        for n in 1..=calls_of(&request, &replace()) {
            let world = || {
                let mut fake = cut_world(&request, &replace(), n);
                let free = fake.stat(Path::new(&target)).is_err();
                free.then(|| {
                    fake.write_file(&target, b"a stranger".to_vec());
                    fake
                })
            };
            let Some(mut probe) = world() else {
                continue;
            };
            let begin = probe.calls();
            resumed(&mut probe, 1, 2, &both).unwrap();
            for second in begin + 1..=probe.calls() {
                let mut fake = world().unwrap();
                if cut_resume(&mut fake, second, &both) == 1
                    || fake.stat(Path::new(&name(2))).is_ok()
                {
                    continue;
                }
                seen += 1;
                let context = format!("n={n} second={second}: {request:?}");
                fake.write_file(&name(2), b"another".to_vec());
                let stranger = fake.hold(Path::new(&target)).unwrap();
                fake.remove_via(&stranger).unwrap();
                let outcome = resumed(&mut fake, 2, 3, &Decisions::default()).unwrap();
                assert!(outcome.completed, "{context}: {outcome:?}");
                assert_eq!(contents_at(&fake, &target), old_of(&target), "{context}");
                assert_eq!(contents_at(&fake, &name(2)), b"another", "{context}");
                // Known: a name lost after it was journalled is the start of the next one, so
                // the file can be `f1 (2) (2).txt` and not `f1 (3).txt` (HANDOFF.md, low).
                let names = [name(3), target.replace("f1.txt", "f1 (2) (2).txt")];
                let found = names
                    .iter()
                    .filter_map(|name| fake.contents(Path::new(name)));
                assert_eq!(found.collect::<Vec<_>>(), [b"alpha"], "{context}");
                assert!(left_over(&fake).is_empty(), "{context}");
            }
        }
        assert!(seen > 0, "{request:?}");
    }
}

/// The owner took the old file away before its turn came. Nothing was put aside, so nothing
/// is missing from there after a cut.
#[test]
fn a_file_that_was_gone_before_its_turn_is_not_called_lost() {
    for request in single_requests() {
        let world = |gone_at: usize| {
            let mut fake = fixture();
            let target = target_of(&request);
            let away = target.replace("f1.txt", "taken away.txt");
            fake.mutate_at(gone_at, move |fake| {
                let _ = fake.rename_noreplace(Path::new(&target), Path::new(&away));
            });
            fake
        };
        let there = |fake: &FakeFs| {
            let target = target_of(&request);
            fake.contents(Path::new(&target)).as_deref() == Some(b"alpha")
        };
        let (gone_at, calls) = (1..)
            .find_map(|gone_at| {
                let mut fake = world(gone_at);
                let outcome = run(&mut fake, &request, 1);
                (there(&fake) && outcome.replaced == 0 && outcome.failed.is_empty())
                    .then(|| (gone_at, fake.calls()))
            })
            .unwrap();
        let mut seen = 0;
        for n in gone_at + 2..=calls {
            let mut fake = world(gone_at);
            fake.kill_at(n);
            let _ = do_run(&mut fake, &request, &replace(), &journal(1));
            fake.disarm();
            let Some(outcome) = resumed(&mut fake, 1, 2, &Decisions::default()) else {
                continue;
            };
            seen += 1;
            assert!(outcome.completed, "n={n}: {request:?}: {outcome:?}");
            assert!(there(&fake), "n={n}: {request:?}: {outcome:?}");
        }
        assert!(seen > 0, "{request:?}");
    }
}

/// What was undone is on the device, for the files that no bin has a hand in.
#[test]
fn an_undone_replacement_outlives_a_power_cut() {
    for request in [
        copy_req(&["C:/src/f1.txt"], "E:/dst"),
        move_req(&["C:/src/f1.txt"], "E:/dst"),
        copy_req(&["C:/src/f1.txt"], "N:/dst"),
    ] {
        let mut fake = fixture();
        fake.lose_renames(LostRenames {
            newest: usize::MAX,
            even_durable: false,
        });
        run(&mut fake, &request, 1);
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{undone:?}");
        fake.crash();
        fake.disarm();
        assert_same(&fake, &fixture(), &format!("{request:?}"));
    }
}

/// Go on with journal 1 and die at call `n`. The journal that counts then.
fn cut_resume(fake: &mut FakeFs, n: usize, decisions: &Decisions) -> usize {
    fake.kill_at(n);
    if let Ok(found) = recover::reconcile(fake, &journal(1)) {
        let _ =
            Engine::new(fake).resume(&found, &journal(2), decisions, true, t0(), &mut run::RunAll);
    }
    fake.disarm();
    match recover::reconcile(fake, &journal(2)) {
        Ok(_) => 2,
        Err(_) => 1,
    }
}

/// A replacement that was called off, or whose files are both to stay, cut a second time. The
/// second cuts are spread over the resume, for first ones spread over the run.
#[test]
fn a_changed_answer_outlives_a_second_cut() {
    for request in single_requests() {
        let target = target_of(&request);
        let beside = target.replace("f1.txt", "f1 (2).txt");
        for first in (1..=calls_of(&request, &replace())).step_by(3) {
            for choice in [ConflictChoice::Skip, ConflictChoice::KeepBoth] {
                let answer = per_destination(&[(&target, choice)]);
                let mut probe = cut_world(&request, &replace(), first);
                let begin = probe.calls();
                if resumed(&mut probe, 1, 2, &answer).is_none() {
                    continue;
                }
                for second in (begin + 1 + first % 2..=probe.calls()).step_by(2) {
                    for go_on in [true, false] {
                        let context = format!(
                            "{choice:?} first={first} second={second} go_on={go_on}: {request:?}"
                        );
                        let mut fake = cut_world(&request, &replace(), first);
                        let mut from = cut_resume(&mut fake, second, &answer);
                        if go_on {
                            // The first journal knows nothing of the new answer.
                            let known = from == 2;
                            let outcome =
                                resumed(&mut fake, from, 3, &Decisions::default()).unwrap();
                            from = 3;
                            assert!(
                                outcome.failed.is_empty() && outcome.uncertain.is_empty(),
                                "{context}: {outcome:?}"
                            );
                            assert!(outcome.backups.is_empty(), "{context}: {outcome:?}");
                            let replaced = contents_at(&fake, &target) == b"alpha";
                            if known && !replaced {
                                assert_eq!(contents_at(&fake, &target), old_of(&target));
                                let there = fake.contents(Path::new(&beside));
                                let both = choice == ConflictChoice::KeepBoth;
                                assert_eq!(there.is_some(), both, "{context}: {outcome:?}");
                                assert_eq!(outcome.completed, both, "{context}: {outcome:?}");
                                assert_eq!(outcome.recycled, 0, "{context}: {outcome:?}");
                            }
                            assert!(left_over(&fake).is_empty(), "{context}");
                        }
                        // The line that says a source is gone may be what was cut.
                        let in_doubt = !go_on && cut_in_a_deletion(&mut fake, &journal(from));
                        match undo::undo(&mut fake, &journal(from), &journal(4), t0()) {
                            Ok(undone) if in_doubt && !undone.completed => {
                                assert_all_there(&mut fake, &context);
                                continue;
                            }
                            Ok(undone) => assert!(undone.completed, "{context}: {undone:?}"),
                            Err(UndoError::NothingToUndo(_)) => {}
                            Err(error) => panic!("{context}: {error}"),
                        }
                        assert_same(&fake, &fixture(), &context);
                    }
                }
            }
        }
    }
}

/// Cancelled, and then cut before it had tidied up: nobody goes on with that job, so a look at
/// it names what is left, and an undo brings everything back.
#[test]
fn a_cancelled_job_that_is_cut_names_what_is_left() {
    for scenario in scenarios() {
        // The sweeps over the mixed ones take the scenarios with a bin and without.
        for from in 1.. {
            let go = |fake: &mut FakeFs| {
                Engine::new(fake).execute_request(
                    &scenario.request,
                    &replace(),
                    &journal(1),
                    t0(),
                    &mut CancelAfter { from, seen: 0 },
                )
            };
            let mut probe = fixture();
            if !go(&mut probe).unwrap().cancelled {
                break;
            }
            for n in 1..=probe.calls() {
                let context = format!("{} from={from} n={n}", scenario.name);
                let mut fake = fixture();
                fake.kill_at(n);
                let _ = go(&mut fake);
                fake.disarm();
                let Ok(found) = recover::reconcile(&mut fake, &journal(1)) else {
                    assert_same(&fake, &fixture(), &context);
                    continue;
                };
                let cancelled = |step: &StepReconciliation| step.state == StepState::Cancelled;
                if !found.steps.iter().any(cancelled) {
                    continue;
                }
                let refused = Engine::new(&mut fake).resume(
                    &found,
                    &journal(2),
                    &Decisions::default(),
                    true,
                    t0(),
                    &mut run::RunAll,
                );
                assert!(refused.is_err(), "{context}");
                let set_aside = found.set_aside.iter().map(|(_, backup)| backup);
                let named: Vec<String> = set_aside
                    .chain(&found.temporaries)
                    .map(|p| text(p))
                    .collect();
                for path in left_over(&fake) {
                    assert!(named.contains(&path), "{context}: {path} not in {named:?}");
                }
                let undone = undo::undo(&mut fake, &journal(1), &journal(3), t0()).unwrap();
                let left = left_over(&fake);
                assert!(left.is_empty(), "{context}: {left:?} is left: {undone:?}");
                if undone.completed {
                    assert_same(&fake, &fixture(), &context);
                }
                assert_all_there(&mut fake, &context);
            }
        }
    }
}

/// An undo speaks of the new file by the name that one has.
#[test]
fn an_undo_names_the_file_that_was_kept_beside() {
    for request in single_requests() {
        let target = target_of(&request);
        let beside = target.replace("f1.txt", "f1 (2).txt");
        let both = per_destination(&[(&target, ConflictChoice::KeepBoth)]);
        // Any cut with something to go on with will do.
        let mut fake = (1..)
            .map(|n| cut_world(&request, &replace(), n))
            .find_map(|mut fake| {
                recover::reconcile(&mut fake, &journal(1)).ok()?;
                Some(fake)
            })
            .unwrap();
        let outcome = resumed(&mut fake, 1, 2, &both).unwrap();
        assert!(outcome.completed, "{outcome:?}");
        fake.replace_file(&beside, b"worked on".to_vec());
        let undone = undo::undo(&mut fake, &journal(2), &journal(3), t0()).unwrap();
        let kept: Vec<String> = undone.kept_reasons().iter().map(|(p, _)| text(p)).collect();
        assert_eq!(kept, [beside], "{undone:?}");
    }
}

// ---- what one job does with one name -------------------------------------------------

/// A folder and a file of one name come from two places: each has an answer of its own.
#[test]
fn a_folder_and_a_file_of_one_name_do_not_share_an_answer() {
    let world = || {
        let mut fake = fixture();
        for path in ["C:/a/x", "C:/b", "C:/t", "D:/t"] {
            fake.create_dir_all(path);
        }
        fake.write_file("C:/a/x/new.txt", b"new".to_vec());
        fake.write_file("C:/a/x/sub/new.txt", b"new too".to_vec());
        fake.write_file("C:/b/x", b"file x".to_vec());
        fake
    };
    let both = ["C:/a/x", "C:/b/x"];
    for (request, root) in [
        (copy_req(&both, "D:/t"), "D:"),
        (move_req(&both, "D:/t"), "D:"),
        (copy_req(&both, "C:/t"), "C:"),
        (move_req(&both, "C:/t"), "C:"),
    ] {
        let moves = matches!(request, Request::Move { .. });
        // A folder is there: the folders merge, and the file replaces no folder.
        let mut fake = world();
        fake.write_file(&format!("{root}/t/x/other.txt"), b"other".to_vec());
        let outcome = run(&mut fake, &request, 1);
        let context = format!("folder, {request:?}: {outcome:?}");
        assert_eq!(contents_at(&fake, &format!("{root}/t/x/new.txt")), b"new");
        let deeper = contents_at(&fake, &format!("{root}/t/x/sub/new.txt"));
        assert_eq!(deeper, b"new too", "{context}");
        assert_eq!(
            contents_at(&fake, &format!("{root}/t/x/other.txt")),
            b"other"
        );
        assert_eq!(contents_at(&fake, "C:/b/x"), b"file x", "{context}");
        assert_eq!(fake.stat(Path::new("C:/a/x")).is_err(), moves, "{context}");
        assert_eq!(outcome.refused.len(), 1, "{context}");
        assert!(
            outcome.refused[0]
                .reason
                .contains("a file does not replace")
        );
        assert!(outcome.failed.is_empty(), "{context}");

        // A file is there: the file replaces it, and the folder does not.
        let mut fake = world();
        fake.write_file(&format!("{root}/t/x"), b"old x".to_vec());
        let outcome = run(&mut fake, &request, 1);
        let context = format!("file, {request:?}: {outcome:?}");
        assert_eq!(contents_at(&fake, &format!("{root}/t/x")), b"file x");
        assert_eq!(contents_at(&fake, "C:/a/x/new.txt"), b"new", "{context}");
        assert_eq!((outcome.replaced, outcome.recycled), (1, 1), "{context}");
        assert!(outcome.failed.is_empty(), "{context}");
        assert!(!outcome.refused.is_empty(), "{context}");
    }
}

/// A file that the job itself is to move or copy is not replaced by another one of it.
#[test]
fn a_file_of_the_job_is_not_replaced_by_another_one_of_it() {
    for request in [
        move_req(&["C:/top/x/x"], "C:/top"),
        copy_req(&["C:/top/x/x"], "C:/top"),
    ] {
        let mut fake = fixture();
        let all = ["C:/top/x/z.txt", "C:/top/x/x/z.txt", "C:/top/x/x/x/z.txt"];
        for path in all {
            fake.write_file(path, path.as_bytes().to_vec());
        }
        let start = snapshot(&fake);
        let outcome = run(&mut fake, &request, 1);
        let context = format!("{request:?}: {outcome:?}");
        assert_eq!((outcome.replaced, outcome.recycled), (1, 1), "{context}");
        assert!(outcome.failed.is_empty(), "{context}");
        assert_eq!(outcome.refused.len(), 1, "{context}");
        assert_eq!(contents_at(&fake, all[0]), all[1].as_bytes(), "{context}");
        assert_eq!(contents_at(&fake, all[2]), all[2].as_bytes(), "{context}");
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{undone:?}");
        assert_as_before(&fake, &start, &context);
    }
}

/// Only what mdfile has just written may still be with a virus scanner. A file in use does not
/// hold up a job of many plain moves.
#[test]
fn only_a_replacement_waits_for_a_file_in_use() {
    for scenario in scenarios() {
        let mut fake = fixture();
        run(&mut fake, &scenario.request, 1);
        assert_eq!(fake.patient_renames(), 2 * scenario.replaced);
    }
    let mut fake = fixture();
    let request = move_req(&["C:/src/f2.txt", "C:/src2"], "C:/dst");
    let outcome = run(&mut fake, &request, 1);
    assert_eq!(outcome.renamed, 2, "{outcome:?}");
    assert_eq!(fake.patient_renames(), 0);
}

// ---- drives that do not keep their word ----------------------------------------------

/// The drive said that a rename was written, and it was not: the disk is what counts. No
/// source is gone for good and no old file thrown away for a new one that has no name.
#[test]
fn a_rename_that_the_drive_only_said_it_had_written_is_done_again() {
    for scenario in scenarios() {
        let mut whole = fixture();
        run(&mut whole, &scenario.request, 1);
        for newest in [1, 2, usize::MAX] {
            for n in 1..=whole.calls() {
                let context = format!("{} newest={newest} n={n}", scenario.name);
                let world = || {
                    let mut fake = fixture();
                    fake.lose_renames(LostRenames {
                        newest,
                        even_durable: true,
                    });
                    fake.crash_at(n);
                    let _ = do_run(&mut fake, &scenario.request, &replace(), &journal(1));
                    fake.disarm();
                    // One bad moment is enough.
                    fake.lose_renames(LostRenames {
                        newest: 0,
                        even_durable: false,
                    });
                    fake
                };
                let mut fake = world();
                let doubtful =
                    left_unproven(&mut fake, &journal(1)) || scenario.name == "copy to FAT";
                let Some(outcome) = resumed(&mut fake, 1, 2, &Decisions::default()) else {
                    assert_same(&fake, &fixture(), &context);
                    continue;
                };
                assert!(
                    left_over(&fake)
                        .iter()
                        .all(|path| path.contains("(replaced ")),
                    "{context}: {outcome:?}"
                );
                if !doubtful {
                    let whole: Vec<Vec<u8>> = files(&whole).into_values().collect();
                    let now: Vec<Vec<u8>> = files(&fake).into_values().collect();
                    let sorted = |mut all: Vec<Vec<u8>>| {
                        all.sort();
                        all
                    };
                    assert_eq!(sorted(now), sorted(whole), "{context}: {outcome:?}");
                    let target = target_of(&scenario.request);
                    assert_eq!(contents_at(&fake, &target), b"alpha", "{context}");
                }
                assert_all_there(&mut fake, &context);

                let mut fake = world();
                let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0());
                let undone = undone.unwrap_or_else(|error| panic!("{context}: {error}"));
                if undone.completed {
                    assert_same(&fake, &fixture(), &context);
                }
                assert_all_there(&mut fake, &context);
            }
        }
    }
}
