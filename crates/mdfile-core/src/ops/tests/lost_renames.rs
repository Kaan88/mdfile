//! Renames that a power cut takes back ([`FakeFs::lose_renames`]): the journal, on another
//! drive, says that they were done, and the disk says that they were not.

use super::*;
use fake::LostRenames;

const LOST: [LostRenames; 4] = [
    lost(1, false),
    lost(usize::MAX, false),
    lost(1, true),
    lost(usize::MAX, true),
];

const fn lost(newest: usize, even_durable: bool) -> LostRenames {
    LostRenames {
        newest,
        even_durable,
    }
}

/// Folders that merge, so that the files in them are renamed one by one.
fn fixture() -> FakeFs {
    let mut fake = fixture_move_same();
    fake.write_file("C:/dst/sub/other.txt", b"beside it".to_vec());
    fake
}

fn scenarios() -> Vec<(&'static str, Request)> {
    let rename = |path: &str, name: &str| Request::Rename {
        path: path.into(),
        new_name: name.to_string(),
    };
    vec![
        ("a file", move_req(&["C:/src/f1.txt"], "C:/dst")),
        (
            "folders that merge",
            move_req(&["C:/src/f1.txt", "C:/src/sub", "C:/src/empty"], "C:/dst"),
        ),
        ("a rename", rename("C:/src/f1.txt", "g1.txt")),
        ("a folder's rename", rename("C:/src/sub", "bus")),
        ("capitals", rename("C:/src/f1.txt", "F1.txt")),
        ("a folder's capitals", rename("C:/src/sub", "SUB")),
    ]
}

fn state(fake: &FakeFs) -> (Vec<fake::FakePathInfo>, BTreeMap<String, Vec<u8>>) {
    let tree = without_working_dates(&tree_without_journal(&fake.tree()), &[]);
    // A folder that was made anew is another one.
    (without_identity(&tree), contents_under(fake, "C:"))
}

fn assert_each_once(fake: &FakeFs, context: &str) {
    let sorted = |fake: &FakeFs| {
        let mut all: Vec<Vec<u8>> = contents_under(fake, "C:").into_values().collect();
        all.sort();
        all
    };
    assert_eq!(sorted(fake), sorted(&fixture()), "{context}");
}

fn for_every_cut(check: impl Fn(FakeFs, &FakeFs, &str)) {
    for (name, request) in scenarios() {
        let mut whole = fixture();
        let outcome = do_run(&mut whole, &request, &skip_decisions(), &journal(1)).unwrap();
        assert!(outcome.completed, "{name}: {outcome:?}");
        for which in LOST {
            for n in 1..=whole.calls() {
                let mut fake = fixture();
                fake.lose_renames(which);
                fake.crash_at(n);
                let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
                fake.disarm();
                let context = format!("{name} {which:?} n={n}");
                assert_each_once(&fake, &context);
                check(fake, &whole, &context);
            }
        }
    }
}

#[test]
fn a_move_whose_renames_were_lost_is_done_again() {
    for_every_cut(|mut fake, whole, context| {
        let found = match recover::reconcile(&mut fake, &journal(1)) {
            Ok(found) => found,
            Err(recover::RecoverError::NoJournal) => {
                assert_eq!(state(&fake), state(&fixture()), "{context}");
                return;
            }
            Err(error) => panic!("{context}: {error}"),
        };
        let outcome = Engine::new(&mut fake)
            .resume(
                &found,
                &journal(2),
                &Decisions::default(),
                true,
                t0(),
                &mut run::RunAll,
            )
            .unwrap();
        assert!(outcome.completed, "{context}: {outcome:?}");
        assert_eq!(state(&fake), state(whole), "{context}");
    });
}

#[test]
fn a_move_whose_renames_were_lost_is_undone() {
    for_every_cut(|mut fake, _, context| {
        match undo::undo(&mut fake, &journal(1), &journal(2), t0()) {
            Ok(undone) => {
                assert!(undone.completed, "{context}: {undone:?}");
                assert_eq!(state(&fake), state(&fixture()), "{context}");
            }
            Err(UndoError::NothingToUndo(_) | UndoError::Journal(_)) => {
                assert_eq!(state(&fake), state(&fixture()), "{context}");
            }
            Err(error) => panic!("{context}: {error}"),
        }
    });
}

#[test]
fn an_undo_whose_renames_were_lost_is_finished_by_another() {
    for (name, request) in scenarios() {
        let done = || {
            let mut fake = fixture();
            do_run(&mut fake, &request, &skip_decisions(), &journal(1)).unwrap();
            fake
        };
        let mut probe = done();
        let begin = probe.calls();
        undo::undo(&mut probe, &journal(1), &journal(2), t0()).unwrap();
        for which in LOST {
            for n in begin + 1..=probe.calls() {
                let context = format!("{name} {which:?} n={n}");
                let mut fake = done();
                fake.lose_renames(which);
                fake.crash_at(n);
                let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
                fake.disarm();
                assert_each_once(&fake, &context);
                let undone = undo::undo(&mut fake, &journal(1), &journal(3), t0()).unwrap();
                assert!(undone.completed, "{context}: {undone:?}");
                assert_eq!(state(&fake), state(&fixture()), "{context}");
            }
        }
    }
}

/// What a job calls done is on the device, on a drive that keeps its word.
#[test]
fn a_finished_move_outlives_a_power_cut() {
    for (name, request) in scenarios() {
        let mut fake = fixture();
        fake.lose_renames(lost(usize::MAX, false));
        do_run(&mut fake, &request, &skip_decisions(), &journal(1)).unwrap();
        let before = state(&fake);
        fake.crash();
        fake.disarm();
        assert_eq!(state(&fake), before, "{name}");

        undo::undo(&mut fake, &journal(1), &journal(2), t0()).unwrap();
        fake.crash();
        fake.disarm();
        assert_eq!(state(&fake), state(&fixture()), "{name}");
    }
}

/// The fake itself: each volume loses its own newest renames and all that came after, and
/// nothing that was flushed.
#[test]
fn a_power_cut_takes_back_what_a_volume_had_not_written() {
    let world = |which| {
        let mut fake = fixture_move_cross();
        fake.lose_renames(which);
        for (from, to) in [
            ("C:/src/f1.txt", "C:/src/1.txt"),
            ("D:/dst/sentinel.txt", "D:/dst/s.txt"),
            ("C:/src/f2.txt", "C:/src/2.txt"),
        ] {
            fake.rename_noreplace(Path::new(from), Path::new(to))
                .unwrap();
        }
        fake.create_dir("C:/src/later");
        fake
    };
    let names = |fake: &mut FakeFs| {
        fake.crash();
        fake.disarm();
        [
            "C:/src/1.txt",
            "C:/src/2.txt",
            "C:/src/later",
            "D:/dst/s.txt",
        ]
        .map(|path| fake.stat(Path::new(path)).is_ok())
    };
    assert_eq!(names(&mut world(lost(0, false))), [true; 4]);
    assert_eq!(
        names(&mut world(lost(1, false))),
        [true, false, false, false]
    );
    assert_eq!(names(&mut world(lost(2, false))), [false; 4]);

    let flushed = |path: &str, which| {
        let mut fake = world(which);
        fake.flush(Path::new(path)).unwrap();
        names(&mut fake)
    };
    let all = lost(usize::MAX, false);
    // Up to the last thing done to it.
    assert_eq!(flushed("C:/src/1.txt", all), [true, false, false, false]);
    assert_eq!(flushed("C:/src/2.txt", all), [true, true, true, false]);
    assert_eq!(flushed("C:/src/later", all), [true, true, true, false]);
    assert_eq!(flushed("D:/dst/s.txt", all), [false, false, false, true]);
    // An entry that nothing was done to brings nothing along.
    assert_eq!(flushed("C:/src/sub/s1.txt", all), [false; 4]);
    assert_eq!(
        flushed("C:/src/2.txt", lost(9, true)),
        [true, true, true, false]
    );

    // One that is to be on the device is, unless the drive only says so.
    for (even_durable, there) in [(false, [true, false, true, false]), (true, [false; 4])] {
        let mut fake = world(lost(usize::MAX, even_durable));
        let (from, to) = ("C:/src/2.txt", "C:/src/3.txt");
        fake.rename_durably(Path::new(from), Path::new(to), Patience::None)
            .unwrap();
        assert_eq!(names(&mut fake), there);
        let at = if even_durable { "C:/src/f2.txt" } else { to };
        assert_eq!(contents_at(&fake, at), b"beta");
    }
}
