//! Replacing files, on the fake. One invariant runs through all of it: at every moment every
//! file the owner had is somewhere they can have it back from. The replaced ones are at their
//! place, in a backup that is named, or in the bin with a ticket.

use super::*;
use fake::LostRenames;

pub(super) const OLD_1: &[u8] = b"the old f1";
const OLD_S1: &[u8] = b"the old s1, longer";

/// Destinations with an `f1.txt` and a `sub` with an `s1.txt` in them: `C:` and `D:` have a
/// bin, `E:` has none, and `N:` is a FAT32 stick. All of the content is told apart by itself.
pub(super) fn fixture() -> FakeFs {
    let mut fake = fixture_move_cross();
    fake.mount("E:", NTFS, 1_000_000_000);
    fake.mount("N:", FAT32, 1_000_000_000);
    fake.create_dir("C:/dst");
    for root in ["C:", "D:", "E:", "N:"] {
        fake.create_dir_all(&format!("{root}/dst/sub"));
        let own = |old: &[u8]| [old, root.as_bytes()].concat();
        fake.write_file(&format!("{root}/dst/f1.txt"), own(OLD_1));
        fake.write_file(&format!("{root}/dst/sub/s1.txt"), own(OLD_S1));
        fake.write_file(&format!("{root}/dst/sub/other.txt"), own(b"beside it"));
        fake.set_attrs(&format!("{root}/dst/f1.txt"), Attrs::READONLY);
        fake.set_attrs(&format!("{root}/dst/sub/s1.txt"), Attrs::HIDDEN);
    }
    fake.write_file("C:/src2/f1.txt", b"second".to_vec());
    fake.add_bin("C:", 1_000_000_000);
    fake.add_bin("D:", 1_000_000_000);
    fake
}

pub(super) fn replace() -> Decisions {
    choice_decisions(ConflictChoice::Replace)
}

pub(super) struct Scenario {
    pub(super) name: &'static str,
    pub(super) request: Request,
    /// How many files are replaced, and how many of those go to a bin.
    pub(super) replaced: usize,
    recycled: usize,
}

pub(super) fn scenarios() -> Vec<Scenario> {
    let scenario = |name, request, replaced, recycled| Scenario {
        name,
        request,
        replaced,
        recycled,
    };
    let mixed = ["C:/src/f1.txt", "C:/src/f2.txt", "C:/src/sub"];
    vec![
        scenario("copy across", copy_req(&mixed, "D:/dst"), 2, 2),
        scenario("move across", move_req(&mixed, "D:/dst"), 2, 2),
        scenario("copy beside", copy_req(&mixed, "C:/dst"), 2, 2),
        scenario("move beside", move_req(&mixed, "C:/dst"), 2, 2),
        scenario("copy, no bin", copy_req(&mixed, "E:/dst"), 2, 0),
        scenario("move, no bin", move_req(&mixed, "E:/dst"), 2, 0),
        scenario("copy to FAT", copy_req(&mixed, "N:/dst"), 2, 0),
    ]
}

pub(super) fn run(fake: &mut FakeFs, request: &Request, n: usize) -> Outcome {
    do_run(fake, request, &replace(), &journal(n)).expect("the run ends by itself")
}

fn exists(fake: &FakeFs, path: &str) -> bool {
    fake.tree().iter().any(|info| info.path == path)
}

/// Every file outside the journals and the bins' own records.
pub(super) fn files(fake: &FakeFs) -> BTreeMap<String, Vec<u8>> {
    ["C:", "D:", "E:", "N:"]
        .iter()
        .flat_map(|root| contents_under(fake, root))
        .filter(|(path, _)| !path.contains("/$Recycle.Bin/$I"))
        .collect()
}

/// The names under which files are in `folder`, sorted.
pub(super) fn names(fake: &FakeFs, folder: &str) -> Vec<String> {
    fake.tree()
        .iter()
        .filter_map(|info| info.path.strip_prefix(&format!("{folder}/")))
        .filter(|name| !name.contains('/'))
        .map(str::to_string)
        .collect()
}

/// The tree as it was, but for the dates of folders something was done in, and for which copy
/// of a moved file it is.
fn quiet(fake: &FakeFs) -> Vec<fake::FakePathInfo> {
    without_identity(&without_working_dates(
        &tree_without_journal(&fake.tree()),
        &[],
    ))
}

/// The tree as [`quiet`] shows it, and every file's content.
pub(super) type Snapshot = (Vec<fake::FakePathInfo>, BTreeMap<String, Vec<u8>>);

pub(super) fn snapshot(fake: &FakeFs) -> Snapshot {
    (quiet(fake), files(fake))
}

pub(super) fn assert_same(fake: &FakeFs, wanted: &FakeFs, context: &str) {
    assert_as_before(fake, &snapshot(wanted), context);
}

pub(super) fn assert_as_before(fake: &FakeFs, (then, contents): &Snapshot, context: &str) {
    let now = quiet(fake);
    let only = |some: &[fake::FakePathInfo], others: &[fake::FakePathInfo]| {
        let odd = some.iter().filter(|info| !others.contains(info));
        odd.cloned().collect::<Vec<_>>()
    };
    let (extra, missing) = (only(&now, then), only(then, &now));
    assert!(
        extra.is_empty() && missing.is_empty(),
        "{context}\nhas {extra:#?}\nnot {missing:#?}"
    );
    assert_eq!(&files(fake), contents, "{context}");
}

/// Everything the owner had is somewhere, on the device, and not under a name that only mdfile
/// knows.
pub(super) fn assert_all_there(fake: &mut FakeFs, context: &str) {
    fake.crash();
    fake.disarm();
    let now = files(fake);
    for (path, content) in files(&fixture()) {
        let at: Vec<&String> = now
            .iter()
            .filter(|(_, kept)| **kept == content)
            .map(|(path, _)| path)
            .collect();
        assert!(
            at.iter().any(|at| !at.contains("~mdfile-")),
            "{context}: the content of {path} is only at {at:?}"
        );
        // An old file is never copied, so there is one of it, and it says what it is.
        if path.contains("/dst/") {
            assert_eq!(at.len(), 1, "{context}: {path} is at {at:?}");
            assert!(
                *at[0] == path || at[0].contains("(replaced ") || at[0].contains("$Recycle.Bin"),
                "{context}: {path} is at {at:?}"
            );
        }
    }
}

#[test]
fn a_new_file_takes_the_old_ones_place_and_undo_gives_it_back() {
    for scenario in scenarios() {
        let context = scenario.name;
        let mut fake = fixture();
        let outcome = run(&mut fake, &scenario.request, 1);
        assert_eq!(
            outcome.replaced, scenario.replaced,
            "{context}: {outcome:?}"
        );
        assert_eq!(
            outcome.recycled, scenario.recycled,
            "{context}: {outcome:?}"
        );
        assert_eq!(
            outcome.backups.len(),
            scenario.replaced - scenario.recycled,
            "{context}: {outcome:?}"
        );
        assert!(
            outcome.failed.is_empty() && outcome.uncertain.is_empty(),
            "{context}: {outcome:?}"
        );
        assert_eq!(
            outcome.completed,
            outcome.backups.is_empty() && outcome.losses.is_empty(),
            "{context}: {outcome:?}"
        );
        let (Request::Copy {
            destination_dir, ..
        }
        | Request::Move {
            destination_dir, ..
        }) = &scenario.request
        else {
            unreachable!()
        };
        let dst = destination_dir.to_str().unwrap();
        assert_eq!(contents_at(&fake, &format!("{dst}/f1.txt")), b"alpha");
        assert_eq!(contents_at(&fake, &format!("{dst}/f2.txt")), b"beta");
        assert_eq!(contents_at(&fake, &format!("{dst}/sub/s1.txt")), b"gamma");
        assert_eq!(
            contents_at(&fake, &format!("{dst}/sub/deep/d1.txt")),
            b"delta"
        );
        assert!(exists(&fake, &format!("{dst}/sub/other.txt")), "{context}");
        // The new file is itself, not the old one's attributes.
        let new = info_of(&fake.tree(), &format!("{dst}/f1.txt"));
        assert!(!new.attrs.contains(Attrs::READONLY), "{context}");
        // Nothing of the way there is left.
        assert!(
            !fake
                .tree()
                .iter()
                .any(|info| info.path.contains("~mdfile-")),
            "{context}"
        );
        for backup in &outcome.backups {
            assert!(!backup.reason.is_empty(), "{context}");
            let old = files(&fixture())[&norm(backup.replaced.to_str().unwrap())].clone();
            assert_eq!(contents_at(&fake, backup.path.to_str().unwrap()), old);
        }
        if matches!(scenario.request, Request::Move { .. }) {
            assert_eq!(names(&fake, "C:/src"), ["empty"], "{context}");
        }
        assert_eq!(fake.holds_active(), 0, "{context}");

        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{context}: {undone:?}");
        assert_same(&fake, &fixture(), context);
        assert_all_there(&mut fake, context);
    }
}

#[test]
fn every_rename_is_on_the_device_before_it_happens() {
    for scenario in scenarios() {
        let mut fake = fixture();
        run(&mut fake, &scenario.request, 1);
        let records = journal_records(&mut fake, &journal(1));
        let mut intents = 0;
        for (at, entry) in records.iter().enumerate() {
            if let Record::Renamed { step, from, to } = &entry.record
                && let Some(Record::Moving {
                    step: planned,
                    from: planned_from,
                    to: planned_to,
                }) = at.checked_sub(1).map(|before| &records[before].record)
            {
                assert_eq!((step, from, to), (planned, planned_from, planned_to));
                intents += 1;
            }
        }
        assert_eq!(intents, 2 * scenario.replaced, "{}", scenario.name);
    }
}

#[derive(Clone, Copy, Debug)]
enum Break {
    Fail,
    Power,
    /// The power goes, and takes back as many renames on each volume as had not been written.
    Renames(usize),
    Process,
    MidCopy,
}

/// Every scenario, broken at every call in every way.
fn for_every_break(check: impl Fn(&Scenario, FakeFs, Option<Result<Outcome, RunError>>, &str)) {
    for scenario in scenarios() {
        let mut probe = fixture();
        run(&mut probe, &scenario.request, 1);
        for kind in [
            Break::Fail,
            Break::Power,
            Break::Renames(1),
            Break::Renames(usize::MAX),
            Break::Process,
            Break::MidCopy,
        ] {
            for n in 1..=probe.calls() + 1 {
                let mut fake = fixture();
                match kind {
                    Break::Fail => fake.fail_at(n),
                    Break::Power => fake.crash_at(n),
                    Break::Renames(newest) => {
                        fake.lose_renames(LostRenames {
                            newest,
                            even_durable: false,
                        });
                        fake.crash_at(n);
                    }
                    Break::Process => fake.kill_at(n),
                    Break::MidCopy => fake.kill_mid_copy_at(n),
                }
                let ended = do_run(&mut fake, &scenario.request, &replace(), &journal(1));
                fake.disarm();
                // Nobody hears from a process that is gone.
                let ended = matches!(kind, Break::Fail).then_some(ended);
                let context = format!("{} {kind:?} n={n}", scenario.name);
                check(&scenario, fake, ended, &context);
            }
        }
    }
}

#[test]
fn a_broken_run_loses_nothing_and_says_what_is_left() {
    for_every_break(|scenario, mut fake, ended, context| {
        let ended = match ended {
            Some(Ok(outcome)) => Some(outcome),
            Some(Err(RunError::Stopped(outcome))) => Some(*outcome),
            Some(Err(_)) => {
                assert_eq!(files(&fake), files(&fixture()), "{context}");
                None
            }
            None => None,
        };
        if let Some(outcome) = ended {
            let named = |path: &str| {
                let is = |other: &PathBuf| norm(other.to_str().unwrap()) == path;
                outcome.backups.iter().any(|backup| is(&backup.path))
                    || outcome.uncertain.iter().any(is)
            };
            for info in fake.tree() {
                let ours = info.path.contains("~mdfile-") || info.path.contains("(replaced ");
                assert!(
                    !ours || info.path.contains("$Recycle.Bin") || named(&info.path),
                    "{context}: {} is left and not named: {outcome:?}",
                    info.path
                );
            }
            for backup in &outcome.backups {
                assert!(
                    exists(&fake, &norm(backup.path.to_str().unwrap())),
                    "{context}: there is no {backup:?}"
                );
            }
            if outcome.completed {
                assert_eq!(outcome.replaced, scenario.replaced, "{context}");
                assert_eq!(outcome.recycled, scenario.recycled, "{context}");
            }
            assert_eq!(fake.holds_active(), 0, "{context}");
        }
        assert_all_there(&mut fake, context);
    });
}

pub(super) fn resumed(
    fake: &mut FakeFs,
    from: usize,
    to: usize,
    decisions: &Decisions,
) -> Option<Outcome> {
    let found = match recover::reconcile(fake, &journal(from)) {
        Ok(found) => found,
        Err(recover::RecoverError::NoJournal) => return None,
        Err(error) => panic!("{error}"),
    };
    let mut engine = Engine::new(fake);
    Some(
        engine
            .resume(
                &found,
                &journal(to),
                decisions,
                true,
                t0(),
                &mut run::RunAll,
            )
            .expect("the resume ends by itself"),
    )
}

/// Whether an entry is what an ordinary copy makes, beside the replacements: `interrupted.rs`
/// is about those, and about what a cut can leave in doubt of them.
fn is_plain(path: &str) -> bool {
    ["f2.txt", "sub/deep", "d1.txt"]
        .iter()
        .any(|name| path.ends_with(name))
}

/// After an undo everything is as it was, whatever became of the ordinary copies: the old
/// files are at their places, and nothing that replacing takes is left.
fn assert_undone(fake: &FakeFs, undone: &UndoOutcome, context: &str) {
    if undone.completed {
        assert_same(fake, &fixture(), context);
        return;
    }
    for (path, reason) in undone.kept_reasons() {
        assert!(
            is_plain(&norm(path.to_str().unwrap())),
            "{context}: {} stays, {reason}",
            path.display()
        );
    }
    assert!(!undone.kept.is_empty(), "{context}: {undone:?}");
    let beside = |fake: &FakeFs| {
        let mut files = files(fake);
        files.retain(|path, _| !is_plain(path));
        files
    };
    assert_eq!(beside(fake), beside(&fixture()), "{context}: {undone:?}");
}

#[test]
fn a_cut_run_resumes_to_what_the_whole_run_makes() {
    for_every_break(|scenario, mut fake, ended, context| {
        if ended.is_some() {
            return;
        }
        let mut whole = fixture();
        run(&mut whole, &scenario.request, 1);
        // Without its stream a copy on the stick is never seen to be whole.
        let in_doubt = left_unproven(&mut fake, &journal(1)) || scenario.name == "copy to FAT";
        // The answers are in the journal: none is needed again.
        let Some(outcome) = resumed(&mut fake, 1, 2, &Decisions::default()) else {
            assert_same(&fake, &fixture(), context);
            return;
        };
        let context = format!("{context}: {outcome:?}");
        // A bin's names are its own.
        let placed = |fake: &FakeFs| {
            let mut there = quiet(fake);
            there.retain(|info| !info.path.contains("$Recycle.Bin/"));
            there
        };
        // A plain copy whose first line was lost is asked about. One that is to replace a file
        // never is: its name tells whose it is.
        assert!(
            in_doubt || outcome.uncertain.is_empty(),
            "{context}: there is no doubt here"
        );
        assert!(
            !fake
                .tree()
                .iter()
                .any(|info| info.path.contains("~mdfile-")),
            "{context}"
        );
        assert!(
            outcome
                .failed
                .iter()
                .all(|failed| in_doubt && is_plain(failed.path.to_str().unwrap())),
            "{context}"
        );
        assert_eq!(outcome.backups.len(), scenario.replaced - scenario.recycled);
        let in_doubt = in_doubt && !outcome.uncertain.is_empty();
        if !in_doubt {
            assert_eq!(placed(&fake), placed(&whole), "{context}");
            assert_eq!(
                files(&fake)
                    .values()
                    .collect::<std::collections::BTreeSet<_>>(),
                files(&whole).values().collect(),
                "{context}"
            );
        }
        assert_eq!(fake.holds_active(), 0, "{context}");
        let undone = undo::undo(&mut fake, &journal(2), &journal(3), t0()).unwrap();
        assert_undone(&fake, &undone, &context);
        assert_all_there(&mut fake, &context);
    });
}

/// Whether a source may be gone without a line that says so.
pub(super) fn cut_in_a_deletion(fake: &mut FakeFs, journal_path: &Path) -> bool {
    let records = journal_records(fake, journal_path);
    let gone = |wanted: usize| {
        records
            .iter()
            .any(|entry| matches!(entry.record, Record::SourceDeleted { step } if step == wanted))
    };
    records
        .iter()
        .any(|entry| matches!(&entry.record, Record::DeleteIntent { step, .. } if !gone(*step)))
}

#[test]
fn a_broken_run_undoes_to_the_start() {
    for_every_break(|_, mut fake, ended, context| {
        // The journal died, or the line that says a source is gone did.
        let in_doubt = matches!(ended, Some(Err(_))) || cut_in_a_deletion(&mut fake, &journal(1));
        match undo::undo(&mut fake, &journal(1), &journal(2), t0()) {
            Ok(undone) if !in_doubt || undone.completed => assert_undone(&fake, &undone, context),
            Ok(undone) => {
                let kept: Vec<String> = undone
                    .kept_reasons()
                    .iter()
                    .map(|(path, _)| norm(path.to_str().unwrap()))
                    .collect();
                for path in files(&fake).keys() {
                    assert!(
                        files(&fixture()).contains_key(path)
                            || kept.contains(path)
                            || path.contains("$Recycle.Bin"),
                        "{context}: {path} is left over and not named: {undone:?}"
                    );
                }
            }
            Err(UndoError::NothingToUndo(_) | UndoError::Journal(_)) => {
                assert_same(&fake, &fixture(), context);
            }
            Err(error) => panic!("{context}: {error}"),
        }
        assert_all_there(&mut fake, context);
    });
}

/// The second cut: spread over the resume, for cuts spread over the run.
#[test]
fn a_resume_cut_short_is_gone_on_with_by_the_next() {
    for scenario in scenarios() {
        let mut probe = fixture();
        run(&mut probe, &scenario.request, 1);
        for first in (1..=probe.calls()).step_by(17) {
            let cut = |n: usize| {
                let mut fake = fixture();
                fake.kill_at(n);
                let _ = do_run(&mut fake, &scenario.request, &replace(), &journal(1));
                fake.disarm();
                fake
            };
            let mut probe = cut(first);
            let begin = probe.calls();
            if resumed(&mut probe, 1, 2, &Decisions::default()).is_none() {
                continue;
            }
            for second in (begin + 1 + first % 3..=probe.calls()).step_by(3) {
                let context = format!("{} first={first} second={second}", scenario.name);
                let mut fake = cut(first);
                fake.kill_at(second);
                if let Ok(found) = recover::reconcile(&mut fake, &journal(1)) {
                    let _ = Engine::new(&mut fake).resume(
                        &found,
                        &journal(2),
                        &Decisions::default(),
                        true,
                        t0(),
                        &mut run::RunAll,
                    );
                }
                fake.disarm();
                assert_all_there(&mut fake, &context);
                // One of the two journals counts, and a third run or an undo goes on from it.
                let from = match recover::reconcile(&mut fake, &journal(2)) {
                    Ok(_) => 2,
                    Err(_) => 1,
                };
                resumed(&mut fake, from, 3, &Decisions::default());
                let undone = undo::undo(&mut fake, &journal(3), &journal(4), t0());
                let undone = undone.unwrap_or_else(|error| panic!("{context}: {error}"));
                assert_undone(&fake, &undone, &context);
                assert_all_there(&mut fake, &context);
            }
        }
    }
}

#[test]
fn an_undo_broken_anywhere_is_finished_by_another_one() {
    for scenario in scenarios() {
        let mut probe = fixture();
        run(&mut probe, &scenario.request, 1);
        let begin = probe.calls();
        undo::undo(&mut probe, &journal(1), &journal(2), t0()).unwrap();
        for (kind, arm) in [
            ("fails", FakeFs::fail_at as fn(&mut FakeFs, usize)),
            ("power", FakeFs::crash_at),
            ("power and renames", |fake, n| {
                fake.lose_renames(LostRenames {
                    newest: usize::MAX,
                    even_durable: false,
                });
                fake.crash_at(n);
            }),
            ("process", FakeFs::kill_at),
        ] {
            for n in begin + 1..=probe.calls() {
                let context = format!("{} {kind} n={n}", scenario.name);
                let mut fake = fixture();
                run(&mut fake, &scenario.request, 1);
                arm(&mut fake, n);
                let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
                fake.disarm();
                // Undoing twice is not going on with a cut undo.
                let done = quiet(&fake) == quiet(&fixture());
                let again = undo::undo(&mut fake, &journal(1), &journal(3), t0())
                    .unwrap_or_else(|error| panic!("{context}: {error}"));
                if !done {
                    assert_undone(&fake, &again, &context);
                }
                assert_all_there(&mut fake, &context);
            }
        }
    }
}

// ---- what stands in the way --------------------------------------------------------

/// Run a planned job after `change` has been at work on the disk.
pub(super) fn run_after(
    fake: &mut FakeFs,
    request: &Request,
    change: impl FnOnce(&mut FakeFs),
) -> (Outcome, Snapshot) {
    let plan = Engine::new(fake).plan(request).expect("it plans");
    change(fake);
    let before = snapshot(fake);
    let outcome = Engine::new(fake)
        .execute(&plan, &replace(), &journal(1), t0(), &mut run::RunAll)
        .expect("the run ends by itself");
    (outcome, before)
}

/// Both ways to bring a new `f1.txt` to `D:/dst`, and the one on a single volume.
pub(super) fn single_requests() -> Vec<Request> {
    vec![
        copy_req(&["C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt"], "D:/dst"),
        move_req(&["C:/src/f1.txt"], "C:/dst"),
    ]
}

pub(super) fn target_of(request: &Request) -> String {
    let (Request::Copy {
        destination_dir, ..
    }
    | Request::Move {
        destination_dir, ..
    }) = request
    else {
        unreachable!()
    };
    format!("{}/f1.txt", destination_dir.display())
}

#[test]
fn a_target_that_changed_since_the_question_is_not_replaced() {
    type Change = fn(&mut FakeFs, &str);
    let changes: [(&str, Change); 5] = [
        ("edited", |fake, path| {
            fake.set_attrs(path, Attrs::default());
            fake.overwrite_file(path, b"worked on".to_vec());
        }),
        ("saved anew", |fake, path| {
            fake.replace_file(path, b"another one".to_vec());
        }),
        ("a folder", |fake, path| {
            let aside = path.replace("f1.txt", "moved.txt");
            fake.rename_noreplace(Path::new(path), Path::new(&aside))
                .unwrap();
            fake.create_dir(path);
        }),
        ("a link", |fake, path| {
            let aside = path.replace("f1.txt", "moved.txt");
            fake.rename_noreplace(Path::new(path), Path::new(&aside))
                .unwrap();
            fake.set_link(path, Reparse::Symlink, "C:/src/f2.txt");
        }),
        ("in the cloud", |fake, path| {
            fake.set_attrs(path, Attrs::PLACEHOLDER);
        }),
    ];
    for request in single_requests() {
        for (name, change) in changes {
            let target = target_of(&request);
            let context = format!("{name}: {request:?}");
            let mut fake = fixture();
            let (outcome, before) = run_after(&mut fake, &request, |fake| change(fake, &target));
            assert_eq!(outcome.replaced, 0, "{context}: {outcome:?}");
            assert_eq!(outcome.refused.len(), 1, "{context}: {outcome:?}");
            assert_eq!(norm(outcome.refused[0].path.to_str().unwrap()), target);
            assert!(!outcome.completed, "{context}");
            assert_as_before(&fake, &before, &context);
        }
    }
}

/// The same while the job runs: at every call of it.
#[test]
fn a_target_that_changes_during_the_run_survives() {
    type Change = fn(&mut FakeFs, &str);
    let changes: [(&str, &[u8], Change); 2] = [
        ("edited", b"worked on", |fake, path| {
            if fake
                .contents(Path::new(path))
                .is_some_and(|c| c.starts_with(OLD_1))
            {
                fake.set_attrs(path, Attrs::default());
                fake.overwrite_file(path, b"worked on".to_vec());
            }
        }),
        ("put there", b"a stranger", |fake, path| {
            if fake.stat(Path::new(path)).is_err() {
                fake.write_file(path, b"a stranger".to_vec());
            }
        }),
    ];
    for request in single_requests() {
        let mut probe = fixture();
        Engine::new(&mut probe).plan(&request).unwrap();
        let asked = probe.calls();
        let mut probe = fixture();
        run(&mut probe, &request, 1);
        for (name, content, change) in changes {
            let mut seen = 0;
            for n in 1..=probe.calls() {
                let context = format!("{name} n={n}: {request:?}");
                let target = target_of(&request);
                let mut fake = fixture();
                let path = target.clone();
                fake.mutate_at(n, move |fake| change(fake, &path));
                let ended = do_run(&mut fake, &request, &replace(), &journal(1));
                fake.disarm();
                if !files(&fake).values().any(|kept| kept == content) {
                    // The change had nothing to change at that moment, or it hit the journal.
                    assert!(
                        fake.contents(Path::new(&target)).is_some(),
                        "{context}: {ended:?}"
                    );
                    continue;
                }
                seen += 1;
                let outcome = ended.unwrap_or_else(|error| panic!("{context}: {error:?}"));
                // An edit before the file is asked about is part of what is replaced.
                if name == "put there" || n >= asked {
                    assert_eq!(outcome.replaced, 0, "{context}: {outcome:?}");
                    assert!(!outcome.completed, "{context}: {outcome:?}");
                    assert_eq!(contents_at(&fake, &target), content, "{context}");
                    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha", "{context}");
                }
                assert!(
                    !fake
                        .tree()
                        .iter()
                        .any(|info| info.path.contains("~mdfile-")),
                    "{context}"
                );
                // The one that was put there while the name was free has it now, so the old
                // one is where the outcome says.
                let old = [OLD_1, &target.as_bytes()[..2]].concat();
                if name == "put there" && outcome.replaced == 0 {
                    assert_eq!(outcome.backups.len(), 1, "{context}: {outcome:?}");
                    let backup = outcome.backups[0].path.to_str().unwrap();
                    assert_eq!(contents_at(&fake, backup), old, "{context}");
                }
            }
            assert!(seen > 0, "{name} never came to pass: {request:?}");
        }
    }
}

#[test]
fn only_a_file_replaces_a_file() {
    for (request, wanted) in [
        (copy_req(&["C:/src/f2.txt"], "D:/dst"), "D:/dst/f2.txt"),
        (move_req(&["C:/src/f2.txt"], "D:/dst"), "D:/dst/f2.txt"),
        (copy_req(&["C:/src/sub"], "D:/dst2"), "D:/dst2/sub"),
        (move_req(&["C:/src/sub"], "D:/dst2"), "D:/dst2/sub"),
    ] {
        let mut fake = fixture();
        fake.create_dir("D:/dst/f2.txt");
        fake.write_file("D:/dst/f2.txt/in it.txt", b"in the folder".to_vec());
        fake.create_dir("D:/dst2");
        fake.write_file("D:/dst2/sub", b"a file called sub".to_vec());
        let before = snapshot(&fake);
        let outcome = run(&mut fake, &request, 1);
        assert_eq!(outcome.replaced, 0, "{outcome:?}");
        assert!(
            !outcome.completed && !outcome.refused.is_empty(),
            "{outcome:?}"
        );
        assert!(
            outcome
                .refused
                .iter()
                .all(|item| under(item.path.to_str().unwrap(), wanted)
                    && item.reason.starts_with("not replaced: ")),
            "{outcome:?}"
        );
        assert_as_before(&fake, &before, wanted);
    }
}

/// The review's gate 14, and gate 13: a file is never replaced by itself, and a target with a
/// second name keeps its content under that one.
#[test]
fn hard_links_are_not_taken_for_other_files() {
    let mut fake = fixture();
    fake.create_dir("C:/dst/again");
    fake.hard_link("C:/src/f1.txt", "C:/dst/again/f1.txt");
    for request in [
        copy_req(&["C:/src/f1.txt"], "C:/dst/again"),
        move_req(&["C:/src/f1.txt"], "C:/dst/again"),
    ] {
        let error = Engine::new(&mut fake).plan(&request).unwrap_err();
        assert!(matches!(error, plan::PlanError::SourceIsDestination(_)));
    }

    // Between the question and the run the target becomes the source.
    let mut fake = fixture();
    let (outcome, before) = run_after(&mut fake, &single_requests()[2], |fake| {
        fake.rename_noreplace(Path::new("C:/dst/f1.txt"), Path::new("C:/dst/old.txt"))
            .unwrap();
        fake.hard_link("C:/src/f1.txt", "C:/dst/f1.txt");
    });
    assert_eq!(outcome.replaced, 0, "{outcome:?}");
    assert_as_before(&fake, &before, "the source itself");

    // Someone works in the old file under its other name while this one is in the bin.
    for worked_on in [false, true] {
        let mut fake = fixture();
        fake.hard_link("D:/dst/f1.txt", "D:/second name.txt");
        let start = snapshot(&fake);
        let outcome = run(&mut fake, &single_requests()[0], 1);
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(contents_at(&fake, "D:/second name.txt"), b"the old f1D:");
        if worked_on {
            // The fake keeps two names apart, so the work is done under both.
            let (payload, _) = fake.in_the_bin("D:").remove(0);
            let in_bin = format!("D:/$Recycle.Bin/{payload}");
            for path in ["D:/second name.txt", &in_bin] {
                fake.set_attrs(path, Attrs::default());
                fake.overwrite_file(path, b"worked on".to_vec());
            }
        }
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        if worked_on {
            assert_eq!(undone.losses.len(), 1, "{undone:?}");
            assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"worked on");
        } else {
            assert!(undone.completed, "{undone:?}");
            assert_as_before(&fake, &start, "two names");
        }
    }
}

#[test]
fn a_name_that_differs_in_its_capitals_comes_back_as_it_was() {
    for request in [
        copy_req(&["C:/src/f1.txt"], "D:/other"),
        move_req(&["C:/src/f1.txt"], "D:/other"),
        move_req(&["C:/src/f1.txt"], "C:/other"),
    ] {
        let mut fake = fixture();
        for root in ["C:", "D:"] {
            fake.write_file(&format!("{root}/other/F1.TXT"), OLD_1.to_vec());
        }
        let start = snapshot(&fake);
        let folder = target_of(&request).replace("/f1.txt", "");
        let outcome = run(&mut fake, &request, 1);
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(names(&fake, &folder), ["f1.txt"]);
        assert_eq!(contents_at(&fake, &format!("{folder}/f1.txt")), b"alpha");
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{undone:?}");
        assert_eq!(names(&fake, &folder), ["F1.TXT"]);
        assert_as_before(&fake, &start, "capitals");
    }
}

#[test]
fn two_files_do_not_take_one_files_place() {
    for (request, target) in [
        (
            copy_req(&["C:/src/f1.txt", "C:/src2/f1.txt"], "D:/dst"),
            "D:/dst",
        ),
        (
            move_req(&["C:/src/f1.txt", "C:/src2/f1.txt"], "D:/dst"),
            "D:/dst",
        ),
        (
            move_req(&["C:/src/f1.txt", "C:/src2/f1.txt"], "C:/dst"),
            "C:/dst",
        ),
    ] {
        let mut fake = fixture();
        let outcome = run(&mut fake, &request, 1);
        assert_eq!((outcome.replaced, outcome.recycled), (1, 1), "{outcome:?}");
        assert_eq!(outcome.refused.len(), 1, "{outcome:?}");
        assert!(outcome.refused[0].reason.contains("already"), "{outcome:?}");
        assert_eq!(contents_at(&fake, &format!("{target}/f1.txt")), b"alpha");
        assert_eq!(contents_at(&fake, "C:/src2/f1.txt"), b"second");
        let here = names(&fake, target);
        assert_eq!(here.iter().filter(|name| name.contains("f1")).count(), 1);
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{undone:?}");
        assert_same(&fake, &fixture(), "twins");

        // With nothing to replace, the second one still does not replace the first.
        let mut fake = fixture();
        fake.create_dir("C:/new");
        fake.create_dir("D:/new");
        let request = match request {
            Request::Copy { sources, .. } => Request::Copy {
                sources,
                destination_dir: "D:/new".into(),
            },
            Request::Move { sources, .. } => Request::Move {
                sources,
                destination_dir: target.replace("dst", "new").into(),
            },
            _ => unreachable!(),
        };
        let start = snapshot(&fake);
        let outcome = run(&mut fake, &request, 1);
        assert_eq!(outcome.replaced, 0, "{outcome:?}");
        assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
        assert_eq!(contents_at(&fake, "C:/src2/f1.txt"), b"second");
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{undone:?}");
        assert_as_before(&fake, &start, "new twins");
    }
}

/// The review's gate 23: whoever has a file open, nothing is forced and nothing is lost.
#[test]
fn a_file_in_use_is_left_alone() {
    for request in single_requests() {
        let target = target_of(&request);
        // The target, from the start.
        let mut fake = fixture();
        fake.open_elsewhere(&target, true);
        let outcome = run(&mut fake, &request, 1);
        assert_eq!(outcome.replaced, 0, "{outcome:?}");
        assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
        assert!(outcome.failed[0].reason.contains("in use"), "{outcome:?}");
        assert_eq!(outcome.copied + outcome.renamed, 0, "{outcome:?}");
        assert_eq!(files(&fake), files(&fixture()), "{request:?}");

        // The new file or the backup, from any moment on.
        let mut probe = fixture();
        run(&mut probe, &request, 1);
        for wanted in ["~mdfile-", "(replaced "] {
            for n in 1..=probe.calls() {
                let context = format!("{wanted} n={n}: {request:?}");
                let mut fake = fixture();
                fake.mutate_at(n, move |fake| {
                    let found = fake.tree().into_iter().find(|info| {
                        info.path.contains(wanted) && !info.path.contains("$Recycle.Bin")
                    });
                    if let Some(info) = found {
                        fake.open_elsewhere(&info.path, true);
                    }
                });
                let outcome = run(&mut fake, &request, 1);
                fake.disarm();
                for info in fake.tree() {
                    if info.path.contains("$Recycle.Bin") {
                        continue;
                    }
                    let named = |path: &Path| norm(path.to_str().unwrap()) == info.path;
                    assert!(
                        !info.path.contains("~mdfile-")
                            || outcome.uncertain.iter().any(|path| named(path)),
                        "{context}: {outcome:?}"
                    );
                    assert!(
                        !info.path.contains("(replaced ")
                            || outcome.backups.iter().any(|backup| named(&backup.path)),
                        "{context}: {outcome:?}"
                    );
                }
                assert_all_there(&mut fake, &context);
            }
        }
    }
}

/// The name that the first replacement of `request` gives the old file.
fn backup_of(request: &Request) -> String {
    let mut fake = fixture();
    run(&mut fake, request, 1);
    journal_records(&mut fake, &journal(1))
        .into_iter()
        .find_map(|entry| match entry.record {
            Record::Moving { to, .. } => Some(norm(&to)),
            _ => None,
        })
        .expect("something is replaced")
}

/// Where the bin does not take the old file, it stays beside the new one and is named.
#[test]
fn a_backup_the_bin_does_not_take_stays() {
    type Setup = fn(&mut FakeFs);
    let cases: [(&str, Setup, &str); 4] = [
        ("off", |fake| fake.switch_bin("D:", false), "turned off"),
        ("small", |fake| fake.resize_bin("D:", 4), "holds 4 at most"),
        (
            "refuses",
            |fake| {
                let backup = backup_of(&copy_req(&["C:/src/f1.txt"], "D:/dst"));
                fake.bin_does(&backup, BinTrouble::Refuses);
            },
            "",
        ),
        ("none", |_| {}, "no Recycle Bin"),
    ];
    for (name, setup, reason) in cases {
        let folder = if name == "none" { "E:/dst" } else { "D:/dst" };
        let mut fake = fixture();
        setup(&mut fake);
        let start = snapshot(&fake);
        let outcome = run(&mut fake, &copy_req(&["C:/src/f1.txt"], folder), 1);
        assert_eq!(
            (outcome.replaced, outcome.recycled),
            (1, 0),
            "{name}: {outcome:?}"
        );
        assert!(
            !outcome.completed && outcome.failed.is_empty(),
            "{name}: {outcome:?}"
        );
        let [backup] = &outcome.backups[..] else {
            panic!("{name}: {outcome:?}");
        };
        assert!(backup.reason.contains(reason), "{name}: {backup:?}");
        assert!(contents_at(&fake, backup.path.to_str().unwrap()).starts_with(OLD_1));
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        assert!(undone.completed, "{name}: {undone:?}");
        assert_as_before(&fake, &start, name);
    }
}

/// A bin that loses an item gets no other one.
#[test]
fn a_bin_that_loses_a_backup_gets_no_more() {
    let mut fake = fixture();
    let request = copy_req(&["C:/src/f1.txt", "C:/src/sub"], "D:/dst");
    fake.bin_does(&backup_of(&request), BinTrouble::Destroys);
    let outcome = run(&mut fake, &request, 1);
    assert_eq!(outcome.untrusted_bins.len(), 1, "{outcome:?}");
    assert_eq!(outcome.replaced, 2, "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
    assert_eq!(outcome.backups.len(), 1, "{outcome:?}");
    assert!(
        outcome.backups[0].reason.contains("went missing"),
        "{outcome:?}"
    );

    // The next job knows, if it is told.
    let decisions = Decisions {
        untrusted_bins: outcome.untrusted_bins,
        ..replace()
    };
    fake.disarm();
    let request = copy_req(&["C:/src2/f1.txt"], "D:/dst");
    let outcome = do_run(&mut fake, &request, &decisions, &journal(2)).unwrap();
    assert_eq!((outcome.replaced, outcome.recycled), (1, 0), "{outcome:?}");
    assert_eq!(outcome.backups.len(), 1, "{outcome:?}");
}

#[test]
fn a_cancel_leaves_no_half_replaced_file() {
    for scenario in scenarios() {
        let mut from = 1;
        loop {
            let context = format!("{} from={from}", scenario.name);
            let mut fake = fixture();
            let outcome = Engine::new(&mut fake)
                .execute_request(
                    &scenario.request,
                    &replace(),
                    &journal(1),
                    t0(),
                    &mut CancelAfter { from, seen: 0 },
                )
                .unwrap();
            for info in fake.tree() {
                assert!(!info.path.contains("~mdfile-"), "{context}: {info:?}");
            }
            // What was replaced before has gone to the bin as well.
            assert_eq!(
                outcome.recycled + outcome.backups.len(),
                outcome.replaced,
                "{context}: {outcome:?}"
            );
            assert!(outcome.recycled <= scenario.recycled, "{context}");
            assert_eq!(fake.holds_active(), 0, "{context}");
            let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
            assert!(undone.completed, "{context}: {undone:?}");
            assert_same(&fake, &fixture(), &context);
            if !outcome.cancelled {
                break;
            }
            from += 1;
        }
        assert!(from > 3, "{}", scenario.name);
    }
}

#[test]
fn a_file_with_streams_replaces_one_where_they_cannot_be() {
    let mut fake = fixture();
    fake.write_file("N:/dst/f2.txt", b"the old f2".to_vec());
    let start = snapshot(&fake);
    let outcome = run(&mut fake, &copy_req(&["C:/src/f2.txt"], "N:/dst"), 1);
    assert_eq!(outcome.replaced, 1, "{outcome:?}");
    assert_eq!(outcome.losses.len(), 1, "{outcome:?}");
    assert_eq!(contents_at(&fake, "N:/dst/f2.txt"), b"beta");
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
    // The copy without its stream is not all that the original is, but it is unchanged.
    assert_eq!(contents_at(&fake, "N:/dst/f2.txt").len(), 10, "{undone:?}");
    assert_as_before(&fake, &start, "streams");
}

/// Names at the limit: the backup's is cut, not refused.
#[test]
fn a_long_name_still_gets_a_backup() {
    let name = format!("{}.txt", "ö".repeat(251));
    let mut fake = fixture();
    fake.write_file(&format!("C:/src/{name}"), b"new".to_vec());
    fake.write_file(&format!("E:/dst/{name}"), b"old".to_vec());
    let outcome = run(
        &mut fake,
        &copy_req(&[&format!("C:/src/{name}")], "E:/dst"),
        1,
    );
    let [backup] = &outcome.backups[..] else {
        panic!("{outcome:?}");
    };
    let backup = backup.path.file_name().unwrap().to_str().unwrap();
    assert!(backup.encode_utf16().count() <= MAX_NAME_CHARS && backup.ends_with(").txt"));
}

/// What an earlier job left in the folder has names of its own, and stays.
#[test]
fn a_later_job_leaves_the_leftovers_of_an_earlier_one_alone() {
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    let mut probe = fixture();
    run(&mut probe, &request, 1);
    for n in 1..=probe.calls() {
        let mut fake = fixture();
        fake.kill_at(n);
        let _ = do_run(&mut fake, &request, &replace(), &journal(1));
        fake.disarm();
        // What a look at the first job's journal says is there.
        let left: Vec<String> = fake
            .tree()
            .into_iter()
            .map(|info| info.path)
            .filter(|path| {
                (path.contains("~mdfile-") || path.contains("(replaced "))
                    && !path.contains("$Recycle.Bin")
            })
            .collect();
        let found = recover::reconcile(&mut fake, &journal(1)).ok();
        let named: Vec<String> = found
            .iter()
            .flat_map(|found| {
                let backups = found.set_aside.iter().map(|(_, backup)| backup);
                backups.chain(&found.temporaries)
            })
            .map(|path| norm(path.to_str().unwrap()))
            .collect();
        for path in &left {
            assert!(named.contains(path), "n={n}: {path} is not among {named:?}");
        }
        assert_eq!(left.len(), named.len(), "n={n}: {left:?} {named:?}");

        let before = files(&fake);
        let outcome = run(&mut fake, &copy_req(&["C:/src2/f1.txt"], "D:/dst"), 2);
        assert!(outcome.completed, "n={n}: {outcome:?}");
        assert_eq!(contents_at(&fake, "D:/dst/f1.txt"), b"second", "n={n}");
        for path in left {
            assert_eq!(files(&fake).get(&path), before.get(&path), "n={n}: {path}");
        }
    }
}

// ---- undo, when things have changed --------------------------------------------------

#[test]
fn a_new_file_that_was_worked_in_stays_and_the_old_one_is_named() {
    for request in single_requests() {
        for bin in [true, false] {
            let target = target_of(&request);
            let mut fake = fixture();
            fake.switch_bin("C:", bin);
            fake.switch_bin("D:", bin);
            let outcome = run(&mut fake, &request, 1);
            fake.overwrite_file(&target, b"worked on".to_vec());
            let before = files(&fake);
            let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
            let context = format!("{request:?} bin={bin}: {undone:?}");
            if matches!(request, Request::Move { .. }) && target.starts_with("C:") {
                // It was renamed and it is renamed back, with the work in it.
                assert!(undone.completed, "{context}");
                assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"worked on");
                assert!(contents_at(&fake, &target).starts_with(OLD_1));
                continue;
            }
            assert!(!undone.completed, "{context}");
            assert_eq!(files(&fake), before, "{context}");
            let reasons = undone.kept_reasons();
            let (_, reason) = reasons
                .iter()
                .find(|(path, _)| norm(path.to_str().unwrap()) == target)
                .unwrap_or_else(|| panic!("{context}"));
            if bin {
                assert!(reason.ends_with("is in the Recycle Bin"), "{context}");
            } else {
                let backup = &outcome.backups[0].path;
                assert!(reason.ends_with(backup.to_str().unwrap()), "{context}");
                assert!(reasons.iter().any(|(path, _)| path == backup), "{context}");
            }
        }
    }
}

#[test]
fn an_old_file_whose_name_is_taken_again_stays_where_it_is() {
    for bin in [true, false] {
        for request in single_requests() {
            let target = target_of(&request);
            let mut probe = fixture();
            probe.switch_bin("C:", bin);
            probe.switch_bin("D:", bin);
            run(&mut probe, &request, 1);
            let begin = probe.calls();
            undo::undo(&mut probe, &journal(1), &journal(2), t0()).unwrap();
            let mut came_between = 0;
            for n in begin + 1..=probe.calls() {
                let context = format!("bin={bin} n={n} {request:?}");
                let mut fake = fixture();
                fake.switch_bin("C:", bin);
                fake.switch_bin("D:", bin);
                run(&mut fake, &request, 1);
                let path = target.clone();
                fake.mutate_at(n, move |fake| {
                    if fake.stat(Path::new(&path)).is_err() {
                        fake.write_file(&path, b"a stranger".to_vec());
                    }
                });
                let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0());
                fake.disarm();
                if files(&fake)
                    .get(&target)
                    .is_some_and(|c| c == b"a stranger")
                {
                    came_between += 1;
                    let undone = undone.unwrap();
                    assert!(!undone.completed, "{context}: {undone:?}");
                    let old = [OLD_1, &target.as_bytes()[..2]].concat();
                    let at = files(&fake)
                        .into_iter()
                        .find(|(_, content)| *content == old)
                        .unwrap_or_else(|| panic!("{context}: the old file is gone"));
                    if !bin {
                        assert!(
                            undone
                                .kept_reasons()
                                .iter()
                                .any(|(path, _)| norm(path.to_str().unwrap()) == at.0),
                            "{context}: {undone:?}"
                        );
                    }
                }
            }
            assert!(came_between > 0, "bin={bin} {request:?}");
        }
    }
}

#[test]
fn an_old_file_that_is_gone_is_said_to_be() {
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    let mut fake = fixture();
    run(&mut fake, &request, 1);
    fake.empty_bin("D:");
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
    assert!(!undone.completed, "{undone:?}");
    let reasons = undone.kept_reasons();
    assert_eq!(reasons[0].0, PathBuf::from("D:/dst/f1.txt"));
    assert!(
        reasons[0].1.contains("no longer in the Recycle Bin"),
        "{undone:?}"
    );

    let request = copy_req(&["C:/src/f1.txt"], "E:/dst");
    let mut fake = fixture();
    let outcome = run(&mut fake, &request, 1);
    fake.rename_noreplace(&outcome.backups[0].path, Path::new("E:/kept by hand.txt"))
        .unwrap();
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
    assert!(!undone.completed, "{undone:?}");
    let reason = &undone.kept_reasons()[0].1;
    assert!(reason.contains("neither beside it nor"), "{undone:?}");
}

/// The owner removes the new file and then asks for the undo: the old one's name is free.
#[test]
fn an_old_file_comes_back_when_the_new_one_was_removed_by_hand() {
    let mut fake = fixture();
    run(&mut fake, &copy_req(&["C:/src/f1.txt"], "D:/dst"), 1);
    let hold = fake.hold(Path::new("D:/dst/f1.txt")).unwrap();
    fake.remove_via(&hold).unwrap();
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
    assert!(undone.completed, "{undone:?}");
    assert_same(&fake, &fixture(), "removed by hand");
}

// ---- answers that come later -----------------------------------------------------------

pub(super) fn per_destination(answers: &[(&str, ConflictChoice)]) -> Decisions {
    Decisions {
        per_destination: answers
            .iter()
            .map(|(path, choice)| (PathBuf::from(path), *choice))
            .collect(),
        ..Decisions::default()
    }
}

pub(super) fn keeping_both() -> Decisions {
    choice_decisions(ConflictChoice::KeepBoth)
}

/// The world after `request` with `decisions` was cut at its call `n`, and what a whole run
/// makes with `now` instead.
pub(super) fn cut_world(request: &Request, decisions: &Decisions, n: usize) -> FakeFs {
    let mut fake = fixture();
    fake.kill_at(n);
    let _ = do_run(&mut fake, request, decisions, &journal(1));
    fake.disarm();
    fake
}

pub(super) fn calls_of(request: &Request, decisions: &Decisions) -> usize {
    let mut probe = fixture();
    do_run(&mut probe, request, decisions, &journal(1)).expect("the clean run finishes");
    probe.calls()
}

/// Both were to stay. After a cut the owner says replace instead: names nobody has begun to
/// work under are open again, and a cut of the resume does not bring the old answer back.
#[test]
fn keep_both_can_become_replace_after_a_cut() {
    for request in [
        copy_req(&["C:/src/f1.txt", "C:/src/sub"], "D:/dst"),
        move_req(&["C:/src/f1.txt", "C:/src/sub"], "D:/dst"),
        move_req(&["C:/src/f1.txt", "C:/src/sub"], "C:/dst"),
    ] {
        let mut replaced = [0; 3];
        for n in 1..=calls_of(&request, &keeping_both()) {
            let context = format!("n={n}: {request:?}");
            let mut fake = cut_world(&request, &keeping_both(), n);
            let Some(outcome) = resumed(&mut fake, 1, 2, &replace()) else {
                continue;
            };
            replaced[outcome.replaced] += 1;
            assert_eq!(outcome.recycled, outcome.replaced, "{context}: {outcome:?}");
            // Every file has one name or the other. None is there twice.
            let now = files(&fake);
            for content in [&b"alpha"[..], b"gamma"] {
                let at = now
                    .iter()
                    .filter(|(path, kept)| *kept == content && path.contains("/dst/"));
                assert!(at.count() <= 1, "{context}: {now:?}");
            }
            let undone = undo::undo(&mut fake, &journal(2), &journal(3), t0()).unwrap();
            if undone.completed {
                assert_same(&fake, &fixture(), &context);
            }
            assert_all_there(&mut fake, &context);

            // The answer is a step of the plan now. Another cut does not lose it.
            if outcome.replaced == 2 {
                let mut probe = cut_world(&request, &keeping_both(), n);
                let begin = probe.calls();
                resumed(&mut probe, 1, 2, &replace());
                for later in (begin + 1..=probe.calls()).step_by(7) {
                    let context = format!("{context} later={later}");
                    let mut fake = cut_world(&request, &keeping_both(), n);
                    fake.kill_at(later);
                    if let Ok(found) = recover::reconcile(&mut fake, &journal(1)) {
                        let _ = Engine::new(&mut fake).resume(
                            &found,
                            &journal(2),
                            &replace(),
                            true,
                            t0(),
                            &mut run::RunAll,
                        );
                    }
                    fake.disarm();
                    if recover::reconcile(&mut fake, &journal(2)).is_ok() {
                        let outcome =
                            resumed(&mut fake, 2, 3, &Decisions::default()).expect("a job");
                        assert!(outcome.failed.is_empty(), "{context}: {outcome:?}");
                        assert!(
                            !files(&fake).keys().any(|path| path.contains(" (2)")),
                            "{context}: both were kept"
                        );
                    }
                    assert_all_there(&mut fake, &context);
                }
            }
        }
        assert!(
            replaced[0] > 0 && replaced[1] > 0 && replaced[2] > 0,
            "{replaced:?}"
        );
    }
}

/// And the other way: a replacement that has not happened yet is called off, or both files
/// stay after all. The old file is back at its name, whatever the cut had done to it.
#[test]
fn a_replacement_can_be_called_off_after_a_cut() {
    for request in single_requests() {
        let target = target_of(&request);
        let old = [OLD_1, &target.as_bytes()[..2]].concat();
        let beside = target.replace("f1.txt", "f1 (2).txt");
        let mut done = 0;
        for n in 1..=calls_of(&request, &replace()) {
            for choice in [ConflictChoice::Skip, ConflictChoice::KeepBoth] {
                let context = format!("{choice:?} n={n}: {request:?}");
                let mut fake = cut_world(&request, &replace(), n);
                let decisions = per_destination(&[(&target, choice)]);
                let Some(outcome) = resumed(&mut fake, 1, 2, &decisions) else {
                    continue;
                };
                assert!(
                    outcome.failed.is_empty() && outcome.uncertain.is_empty(),
                    "{context}: {outcome:?}"
                );
                if contents_at(&fake, &target) == b"alpha" {
                    // It had happened. What is done stays done.
                    done += 1;
                    assert!(outcome.completed, "{context}: {outcome:?}");
                } else {
                    assert_eq!(contents_at(&fake, &target), old, "{context}");
                    let kept = files(&fake).get(&beside).cloned();
                    if choice == ConflictChoice::Skip {
                        assert_eq!(outcome.skipped.len(), 1, "{context}: {outcome:?}");
                        assert_eq!(kept, None, "{context}");
                        assert_same(&fake, &fixture(), &context);
                    } else {
                        assert!(outcome.completed, "{context}: {outcome:?}");
                        assert_eq!(kept.as_deref(), Some(&b"alpha"[..]), "{context}");
                    }
                    assert!(outcome.backups.is_empty(), "{context}: {outcome:?}");
                }
                assert!(
                    !fake
                        .tree()
                        .iter()
                        .any(|info| info.path.contains("~mdfile-")),
                    "{context}"
                );
                let undone = undo::undo(&mut fake, &journal(2), &journal(3), t0()).unwrap();
                assert!(undone.completed, "{context}: {undone:?}");
                assert_same(&fake, &fixture(), &context);
            }
        }
        assert!(done > 0, "{request:?}");
    }
}

/// Another file has the name by the time the job goes on. The answer was not about that one.
#[test]
fn a_later_replace_is_not_about_a_stranger() {
    let request = copy_req(&["C:/src/f1.txt"], "D:/dst");
    // Cut as soon as there is a job to go on with.
    let mut fake = (1..)
        .map(|n| cut_world(&request, &keeping_both(), n))
        .find_map(|mut fake| {
            recover::reconcile(&mut fake, &journal(1)).ok()?;
            Some(fake)
        })
        .expect("a journal");
    fake.set_attrs("D:/dst/f1.txt", Attrs::default());
    fake.replace_file("D:/dst/f1.txt", b"a stranger".to_vec());
    let before = files(&fake);
    let outcome = resumed(&mut fake, 1, 2, &replace()).expect("a job");
    assert_eq!(outcome.replaced, 0, "{outcome:?}");
    assert_eq!(outcome.skipped.len(), 1, "{outcome:?}");
    assert!(!outcome.completed);
    assert_eq!(files(&fake), before);
}

/// What a later run reads is what was written, with and without identities, and with every
/// letter that JSON has to escape.
#[test]
fn a_replace_step_reads_back_as_it_was_written() {
    use journal::JournalWriter;
    let identity = |file| {
        Some(FileIdentity {
            volume: VolumeId(7),
            file,
        })
    };
    let step = |known: bool| Step::Replace {
        source: "C:/src/a \"b\".txt".into(),
        source_identity: identity(u128::MAX).filter(|_| known),
        destination: "D:/dst/é, {x}.txt".into(),
        parent_identity: identity(2).filter(|_| known),
        temporary: known.then(|| "D:/dst/~mdfile-0000000a.tmp".into()),
        old: Replaced {
            path: "D:/dst/É, {x}.txt".into(),
            identity: identity(3).filter(|_| known),
            size: u64::MAX,
            modified: -5,
        },
        backup: "D:/dst/É, {x} (replaced 00000a).txt".into(),
    };
    let steps = vec![step(true), step(false)];
    let moving = Record::Moving {
        step: 1,
        from: "D:/dst/É, {x}.txt".into(),
        to: "D:/dst/É, {x} (replaced 00000a).txt".into(),
    };
    let mut fake = fixture();
    let mut writer = JournalWriter::create(&mut fake, &journal(1), OpKind::Copy, &[], &steps)
        .expect("it is written");
    writer.write_now(&mut fake, &moving).expect("it is written");
    let read: Vec<Record> = read_journal(&mut fake, &journal(1))
        .expect("it reads")
        .into_iter()
        .map(|entry| entry.record)
        .collect();
    assert_eq!(read[1..], [Record::Plan { steps }, moving]);
}
