//! Every way a run can be cut short, at every call: the power goes, the process dies
//! with everything still cached, or it dies halfway through a file. After each, the job
//! is resumed or undone, and then the power goes once more: whatever the engine took for
//! safe has to be on the disk by then.
//!
//! The scenarios carry the decisions a plain sweep leaves out: a name already taken and
//! skipped, one skipped only while running, and two sources of one name that both stay.

use super::*;

#[derive(Clone, Copy, Debug)]
enum Cut {
    /// The power goes after the call.
    Power,
    /// The process dies after the call.
    Process,
    /// The process dies halfway through the call, if it is a copy.
    MidCopy,
}

struct Scenario {
    name: &'static str,
    fixture: fn() -> FakeFs,
    request: Request,
    decisions: Decisions,
}

fn keep_both() -> Decisions {
    choice_decisions(ConflictChoice::KeepBoth)
}

/// `f1.txt` at the destination already, and a second folder with an `f1.txt` in it.
pub(super) fn fixture_taken_names() -> FakeFs {
    let mut fake = fixture_move_cross();
    fake.write_file("D:/dst/f1.txt", b"the owner's own".to_vec());
    fake.write_file("C:/src2/f1.txt", b"second".to_vec());
    fake
}

/// The second folder alone: its `f1.txt` meets the first one's only while running.
pub(super) fn fixture_same_names() -> FakeFs {
    let mut fake = fixture_move_cross();
    fake.write_file("C:/src2/f1.txt", b"second".to_vec());
    fake
}

/// Two folders called `x`, each with a file of its own and one name in common.
fn fixture_same_folders() -> FakeFs {
    let mut fake = fixture_move_cross();
    for (path, content) in [
        ("C:/a/x/1.txt", "one"),
        ("C:/a/x/both.txt", "both of a"),
        ("C:/b/x/2.txt", "two"),
        ("C:/b/x/both.txt", "both of b"),
    ] {
        fake.write_file(path, content.as_bytes().to_vec());
    }
    fake.set_attrs("C:/b/x", Attrs::HIDDEN);
    fake
}

/// A file has the name of the folder that is to come.
fn fixture_file_for_folder() -> FakeFs {
    let mut fake = fixture_move_cross();
    fake.write_file("D:/dst/sub", b"a file called sub".to_vec());
    fake
}

fn scenarios() -> Vec<Scenario> {
    let mixed = ["C:/src/f1.txt", "C:/src/f2.txt", "C:/src/sub"];
    let twins = ["C:/src/f1.txt", "C:/src2/f1.txt", "C:/src/f2.txt"];
    let scenario = |name, fixture, request, decisions| Scenario {
        name,
        fixture,
        request,
        decisions,
    };
    vec![
        scenario(
            "copy a folder",
            fixture_move_cross,
            copy_req(&["C:/src"], "D:/dst"),
            skip_decisions(),
        ),
        scenario(
            "move a folder",
            fixture_move_cross,
            move_req(&["C:/src"], "D:/dst"),
            skip_decisions(),
        ),
        scenario(
            "move on one volume",
            fixture_move_same,
            move_req(&["C:/src/f1.txt", "C:/src/sub"], "C:/dst"),
            skip_decisions(),
        ),
        scenario(
            "copy, one skipped",
            fixture_taken_names,
            copy_req(&mixed, "D:/dst"),
            skip_decisions(),
        ),
        scenario(
            "move, one skipped",
            fixture_taken_names,
            move_req(&mixed, "D:/dst"),
            skip_decisions(),
        ),
        scenario(
            "copy, one name twice, second skipped",
            fixture_same_names,
            copy_req(&twins, "D:/dst"),
            skip_decisions(),
        ),
        scenario(
            "move, one name twice, second skipped",
            fixture_same_names,
            move_req(&twins, "D:/dst"),
            skip_decisions(),
        ),
        scenario(
            "copy, one name twice, both kept",
            fixture_same_names,
            copy_req(&twins, "D:/dst"),
            keep_both(),
        ),
        scenario(
            "move, one name twice, both kept",
            fixture_same_names,
            move_req(&twins, "D:/dst"),
            keep_both(),
        ),
        scenario(
            "copy, one name three times, all kept",
            fixture_taken_names,
            copy_req(&twins, "D:/dst"),
            keep_both(),
        ),
        scenario(
            "copy, a file in a folder's place, both kept",
            fixture_file_for_folder,
            copy_req(&["C:/src/sub", "C:/src/f1.txt"], "D:/dst"),
            keep_both(),
        ),
        scenario(
            "move, a file in a folder's place, both kept",
            fixture_file_for_folder,
            move_req(&["C:/src/sub", "C:/src/f1.txt"], "D:/dst"),
            keep_both(),
        ),
        scenario(
            "copy, two folders of one name",
            fixture_same_folders,
            copy_req(&["C:/a/x", "C:/b/x"], "D:/dst"),
            keep_both(),
        ),
        scenario(
            "move, two folders of one name",
            fixture_same_folders,
            move_req(&["C:/a/x", "C:/b/x"], "D:/dst"),
            keep_both(),
        ),
        scenario(
            "move, one name three times, all kept",
            fixture_taken_names,
            move_req(&twins, "D:/dst"),
            keep_both(),
        ),
    ]
}

/// Every file outside the journals, by path.
fn files(fake: &FakeFs) -> BTreeMap<String, Vec<u8>> {
    let mut all = contents_under(fake, "C:");
    all.extend(contents_under(fake, "D:"));
    all
}

fn cut_run(scenario: &Scenario, cut: Cut, k: usize) -> FakeFs {
    let mut fake = (scenario.fixture)();
    match cut {
        Cut::Power => fake.crash_at(k),
        Cut::Process => fake.kill_at(k),
        Cut::MidCopy => fake.kill_mid_copy_at(k),
    }
    let _ = do_run(
        &mut fake,
        &scenario.request,
        &scenario.decisions,
        &journal(1),
    );
    fake.disarm();
    fake
}

/// Every file the owner had is still somewhere, even if the power goes right now. The
/// fixtures give every file content of its own, so content tells them apart.
fn assert_nothing_lost(fake: &mut FakeFs, originals: &BTreeMap<String, Vec<u8>>, context: &str) {
    fake.crash();
    fake.disarm();
    let now = files(fake);
    for (path, content) in originals {
        assert!(
            now.values().any(|kept| kept == content),
            "{context}: the content of {path} is nowhere any more"
        );
    }
    // What stood at the destination before is not the operation's to touch.
    for (path, content) in originals.iter().filter(|(path, _)| under(path, "D:")) {
        assert_eq!(now.get(path), Some(content), "{context}: {path} changed");
    }
}

fn assert_same_tree(actual: &[fake::FakePathInfo], wanted: &[fake::FakePathInfo], context: &str) {
    let only = |some: &[fake::FakePathInfo], others: &[fake::FakePathInfo]| {
        some.iter()
            .filter(|info| !others.contains(info))
            .cloned()
            .collect::<Vec<_>>()
    };
    let (extra, missing) = (only(actual, wanted), only(wanted, actual));
    assert!(
        extra.is_empty() && missing.is_empty(),
        "{context}\nhas {extra:#?}\nnot {missing:#?}"
    );
}

fn for_every_cut(check: impl Fn(&Scenario, usize, FakeFs, &str)) {
    for scenario in scenarios() {
        let mut probe = (scenario.fixture)();
        do_run(
            &mut probe,
            &scenario.request,
            &scenario.decisions,
            &journal(1),
        )
        .expect("the clean run finishes");
        for cut in [Cut::Power, Cut::Process, Cut::MidCopy] {
            for k in 1..=probe.calls() + 1 {
                let context = format!("{} {cut:?} k={k}", scenario.name);
                check(&scenario, k, cut_run(&scenario, cut, k), &context);
            }
        }
    }
}

fn resume_all(fake: &mut FakeFs, decisions: &Decisions, context: &str) -> Option<Outcome> {
    let report = match recover::reconcile(fake, &journal(1)) {
        Ok(report) => report,
        Err(recover::RecoverError::NoJournal) => return None,
        Err(error) => panic!("{context}: {error}"),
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
            .unwrap_or_else(|error| panic!("{context}: {error:?}")),
    )
}

#[test]
fn a_cut_run_resumes_to_what_the_whole_run_makes() {
    for_every_cut(|scenario, _, mut fake, context| {
        let mut clean = (scenario.fixture)();
        let originals = files(&clean);
        let whole = do_run(
            &mut clean,
            &scenario.request,
            &scenario.decisions,
            &journal(1),
        )
        .expect("the clean run finishes");
        let in_doubt = left_unproven(&mut fake, &journal(1));
        let Some(outcome) = resume_all(&mut fake, &scenario.decisions, context) else {
            assert_eq!(files(&fake), originals, "{context}: nothing had begun");
            return;
        };
        if in_doubt {
            assert!(
                !outcome.completed,
                "{context}: something in doubt was passed over: {outcome:?}"
            );
        } else {
            assert_same_tree(
                &settled(&without_identity(&tree_without_journal(&fake.tree()))),
                &settled(&without_identity(&tree_without_journal(&clean.tree()))),
                &format!("{context}: {outcome:?}"),
            );
            assert_eq!(files(&fake), files(&clean), "{context}");
            assert_eq!(outcome.completed, whole.completed, "{context}");
            assert_eq!(outcome.skipped, whole.skipped, "{context}");
            assert!(
                outcome.failed.is_empty()
                    && outcome.uncertain.is_empty()
                    && outcome.sources_left.is_empty(),
                "{context}: {outcome:?}"
            );
        }
        assert_eq!(fake.holds_active(), 0, "{context}");
        assert_nothing_lost(&mut fake, &originals, context);
    });
}

/// Undo of `journal_path`: everything the owner had is back where it was, or named.
fn assert_undone(
    fake: &mut FakeFs,
    journal_path: &Path,
    before: &[fake::FakePathInfo],
    originals: &BTreeMap<String, Vec<u8>>,
    context: &str,
) {
    let undone = match undo::undo(fake, journal_path, &journal(9), t0()) {
        Ok(undone) => undone,
        // No journal yet, or nothing planned in it: nothing had begun.
        Err(UndoError::Journal(_) | UndoError::NothingToUndo(_)) => {
            assert_eq!(&files(fake), originals, "{context}");
            return;
        }
        Err(error) => panic!("{context}: {error}"),
    };
    let kept: Vec<String> = undone
        .kept_reasons()
        .iter()
        .map(|(path, _)| norm(&path.to_string_lossy()))
        .collect();
    assert_eq!(
        undone.completed,
        kept.is_empty(),
        "{context}: an undo that kept something is not complete: {undone:?}"
    );
    if undone.completed {
        let quiet = |tree: &[fake::FakePathInfo]| {
            without_identity(&without_working_dates(&tree_without_journal(tree), &[]))
        };
        assert_same_tree(&quiet(&fake.tree()), &quiet(before), context);
    }
    let had: Vec<&str> = before.iter().map(|info| info.path.as_str()).collect();
    for info in tree_without_journal(&fake.tree()) {
        assert!(
            had.contains(&info.path.as_str()) || kept.iter().any(|path| under(path, &info.path)),
            "{context}: {} is left over and not named: {undone:?}",
            info.path
        );
    }
    assert_eq!(fake.holds_active(), 0, "{context}");
    assert_nothing_lost(fake, originals, context);
}

#[test]
fn a_cut_run_undoes_or_says_what_stays() {
    for_every_cut(|scenario, _, mut fake, context| {
        let start = (scenario.fixture)();
        assert_undone(
            &mut fake,
            &journal(1),
            &start.tree(),
            &files(&start),
            context,
        );
    });
}

#[test]
fn a_resumed_run_undoes_from_its_own_journal() {
    for_every_cut(|scenario, _, mut fake, context| {
        if resume_all(&mut fake, &scenario.decisions, context).is_none() {
            return;
        }
        let start = (scenario.fixture)();
        assert_undone(
            &mut fake,
            &journal(2),
            &start.tree(),
            &files(&start),
            context,
        );
    });
}

/// A second cut, during the resume, at every call of it.
#[test]
fn a_resume_cut_short_loses_nothing() {
    for scenario in scenarios() {
        let mut probe = (scenario.fixture)();
        let originals = files(&probe);
        do_run(
            &mut probe,
            &scenario.request,
            &scenario.decisions,
            &journal(1),
        )
        .expect("the clean run finishes");
        for k in (1..=probe.calls()).step_by(7) {
            let mut world = cut_run(&scenario, Cut::Process, k);
            let begun = world.calls();
            if resume_all(&mut world, &scenario.decisions, "probe").is_none() {
                continue;
            }
            for later in begun + 1..=world.calls() {
                let context = format!("{} k={k} later={later}", scenario.name);
                let mut fake = cut_run(&scenario, Cut::Process, k);
                fake.kill_at(later);
                if let Ok(report) = recover::reconcile(&mut fake, &journal(1)) {
                    let _ = Engine::new(&mut fake).resume(
                        &report,
                        &journal(2),
                        &scenario.decisions,
                        true,
                        t0(),
                        &mut run::RunAll,
                    );
                }
                fake.disarm();
                assert_nothing_lost(&mut fake, &originals, &context);
            }
        }
    }
}
