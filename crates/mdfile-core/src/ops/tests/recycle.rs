//! Delete to the Recycle Bin on the fake: what is refused, what a run writes down, and
//! what recovery and undo make of it after a failure at every call (the review's gates
//! 26 to 30). One invariant runs through all of it: every file the owner had is still
//! there with its content, exactly once, at its place or in the bin.

use super::*;
use crate::ops::plan::NotRecyclable;

const ROOM: u64 = 10_000;

/// `C:` and `D:` have bins, `E:` has none; `C:/src` is the usual tree.
fn fixture() -> FakeFs {
    let mut fake = fixture_move_cross();
    fake.mount("E:", NTFS, 1_000_000);
    fake.write_file("E:/stick.txt", b"no bin here".to_vec());
    fake.write_file("C:/other/f1.txt", b"the other f1".to_vec());
    fake.write_file("D:/far.txt", b"far".to_vec());
    fake.add_bin("C:", ROOM);
    fake.add_bin("D:", ROOM);
    // Something the owner deleted earlier. Nothing here may touch it.
    fake.write_file("C:/$Recycle.Bin/$ROLD000.txt", b"deleted long ago".to_vec());
    fake.write_file("C:/$Recycle.Bin/$IOLD000.txt", b"C:/old.txt".to_vec());
    fake
}

fn recycle_req(items: &[&str]) -> Request {
    Request::Recycle {
        items: items.iter().map(PathBuf::from).collect(),
    }
}

/// Files and a folder on two volumes, two of them with one name.
fn everything() -> Request {
    recycle_req(&[
        "C:/src/f1.txt",
        "C:/src/sub",
        "D:/far.txt",
        "C:/other/f1.txt",
    ])
}

fn send(fake: &mut FakeFs, request: &Request, n: usize) -> Result<Outcome, RunError> {
    do_run(fake, request, &Decisions::default(), &journal(n))
}

fn sent(fake: &mut FakeFs, request: &Request, n: usize) -> Outcome {
    send(fake, request, n).expect("the run ends by itself")
}

fn undone(fake: &mut FakeFs, original: usize, own: usize) -> UndoOutcome {
    undo::undo(fake, &journal(original), &journal(own), t0()).expect("the undo runs")
}

fn resumed(fake: &mut FakeFs, original: usize, own: usize) -> Outcome {
    let found = recover::reconcile(fake, &journal(original)).expect("the journal reads");
    Engine::new(fake)
        .resume(
            &found,
            &journal(own),
            &Decisions::default(),
            false,
            t0(),
            &mut run::RunAll,
        )
        .expect("the resume runs")
}

fn exists(fake: &FakeFs, path: &str) -> bool {
    fake.tree().iter().any(|info| info.path == path)
}

/// Every file by identity: where it is and what is in it. The bin's records are left out.
fn by_identity(fake: &FakeFs) -> BTreeMap<FileIdentity, Vec<(String, Vec<u8>)>> {
    let mut files: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for info in tree_without_journal(&fake.tree()) {
        if info.is_dir || info.path.contains("/$Recycle.Bin/$I") {
            continue;
        }
        let content = contents_at(fake, &info.path);
        let identity = info.identity.expect("these volumes have identities");
        files
            .entry(identity)
            .or_default()
            .push((info.path, content));
    }
    files
}

/// Nothing is lost, doubled or changed, and what was in the bin before is still there.
fn assert_all_kept(fake: &FakeFs, before: &FakeFs, context: &str) {
    let (now, then) = (by_identity(fake), by_identity(before));
    let contents = |files: &BTreeMap<FileIdentity, Vec<(String, Vec<u8>)>>| {
        files
            .iter()
            .map(|(identity, at)| (*identity, at.iter().map(|(_, c)| c.clone()).collect()))
            .collect::<BTreeMap<FileIdentity, Vec<Vec<u8>>>>()
    };
    assert_eq!(contents(&now), contents(&then), "{context}");
    assert!(
        exists(fake, "C:/$Recycle.Bin/$ROLD000.txt")
            && exists(fake, "C:/$Recycle.Bin/$IOLD000.txt"),
        "{context}: an item of the owner's left the bin"
    );
}

/// The tree without journals, and without the dates that folders get from work in them.
fn quiet(fake: &FakeFs) -> Vec<fake::FakePathInfo> {
    without_working_dates(&tree_without_journal(&fake.tree()), &[])
}

fn refusals(fake: &mut FakeFs, items: &[&str]) -> Vec<(String, Refusal)> {
    let plan = Engine::new(fake)
        .plan(&recycle_req(items))
        .expect("planning works");
    plan.refused
        .into_iter()
        .map(|item| (norm(&item.path.to_string_lossy()), item.refusal))
        .collect()
}

fn refusal(fake: &mut FakeFs, item: &str) -> NotRecyclable {
    match refusals(fake, &[item]).pop() {
        Some((_, Refusal::NotRecyclable(why))) => why,
        other => panic!("{item} was not refused: {other:?}"),
    }
}

fn tickets(fake: &mut FakeFs, n: usize) -> Vec<(usize, bin::BinTicket)> {
    journal_records(fake, &journal(n))
        .into_iter()
        .filter_map(|entry| match entry.record {
            Record::Recycled { step, ticket } => Some((step, ticket)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_delete_goes_to_the_bin_with_a_ticket_and_undo_brings_it_back() {
    let mut fake = fixture();
    let before = fixture();
    let outcome = sent(&mut fake, &everything(), 1);
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(outcome.recycled, 4);
    for gone in [
        "C:/src/f1.txt",
        "C:/src/sub",
        "C:/src/sub/deep/d1.txt",
        "D:/far.txt",
        "C:/other/f1.txt",
    ] {
        assert!(!exists(&fake, gone), "{gone}");
    }
    assert_all_kept(&fake, &before, "after the delete");

    // Each ticket names the item it is for, and the folder went as one item.
    let written = tickets(&mut fake, 1);
    let start = before.tree();
    assert_eq!(written.len(), 4);
    for (_, ticket) in &written {
        let original = norm(&ticket.original.to_string_lossy());
        assert_eq!(
            Some(ticket.identity),
            info_of(&start, &original).identity,
            "{original}"
        );
        let volume = &original[..2];
        let place = format!("{volume}/$Recycle.Bin/{}", ticket.payload);
        assert_eq!(
            info_of(&fake.tree(), &place).identity,
            Some(ticket.identity)
        );
    }

    let back = undone(&mut fake, 1, 2);
    assert!(back.completed, "{back:?}");
    assert_eq!(back.restored, 4);
    // The bin's records went with the items.
    assert_same(&fake, &before, "after the undo");
    // A second undo finds everything back.
    let again = undone(&mut fake, 1, 3);
    assert!(again.completed, "{again:?}");
    assert_same(&fake, &before, "after the second undo");
}

fn assert_same(fake: &FakeFs, before: &FakeFs, context: &str) {
    let (now, then) = (quiet(fake), quiet(before));
    for info in &now {
        assert!(then.contains(info), "{context}: {info:?} is new");
    }
    for info in &then {
        assert!(now.contains(info), "{context}: {info:?} is missing");
    }
}

#[test]
fn intents_reach_the_device_before_windows_hears_of_the_items() {
    let mut fake = fixture();
    sent(&mut fake, &everything(), 1);
    let records: Vec<Record> = journal_records(&mut fake, &journal(1))
        .into_iter()
        .map(|entry| entry.record)
        .collect();
    let at = |wanted: &dyn Fn(&Record) -> bool| records.iter().position(wanted).expect("a record");
    for step in 0..4 {
        let intent = at(&|record| *record == Record::RecycleIntent { step });
        let done = at(&|record| matches!(record, Record::Recycled { step: s, .. } if *s == step));
        assert!(intent < done, "{records:?}");
    }
    // A power cut right after the call to the bin keeps the intents.
    let mut probe = fixture();
    let first = (1..)
        .find(|call| {
            probe = fixture();
            probe.crash_at(*call);
            let _ = send(&mut probe, &everything(), 1);
            !probe.batches().is_empty()
        })
        .expect("the bin is called");
    assert!(first > 1);
    probe.disarm();
    let kept = journal_records(&mut probe, &journal(1));
    assert!(
        kept.iter()
            .any(|entry| entry.record == Record::RecycleIntent { step: 0 }),
        "{kept:?}"
    );
    assert!(tickets(&mut probe, 1).is_empty());
}

// ---- gate 26: nothing the bin might not take is sent -------------------------------

#[test]
fn what_the_bin_would_not_take_is_refused_before_anything_is_sent() {
    let mut fake = fixture();
    fake.write_file("C:/big.bin", vec![1; ROOM as usize + 1]);
    fake.write_file("C:/large.bin", vec![1; ROOM as usize - 5]);
    fake.set_link("C:/link", Reparse::Junction, "C:/src");
    fake.write_file("C:/cloud/deep/file.txt", b"x".to_vec());
    fake.set_attrs("C:/cloud/deep/file.txt", Attrs::PLACEHOLDER);
    assert_eq!(refusal(&mut fake, "E:/stick.txt"), NotRecyclable::NoBin);
    assert_eq!(
        refusal(&mut fake, "C:/big.bin"),
        NotRecyclable::TooLarge {
            size: ROOM + 1,
            capacity: ROOM
        }
    );
    // The bin holds 26 bytes from before.
    assert!(matches!(
        refusal(&mut fake, "C:/large.bin"),
        NotRecyclable::NoRoom { room, .. } if room < ROOM - 5
    ));
    assert_eq!(refusal(&mut fake, "C:/link"), NotRecyclable::Link);
    for cloud in ["C:/cloud", "C:/cloud/deep", "C:/cloud/deep/file.txt"] {
        assert_eq!(refusal(&mut fake, cloud), NotRecyclable::Placeholder);
    }
    assert_eq!(refusal(&mut fake, "C:"), NotRecyclable::Volume);
    for inside in ["C:/$Recycle.Bin", "C:/$Recycle.Bin/$ROLD000.txt"] {
        assert_eq!(refusal(&mut fake, inside), NotRecyclable::InTheBin);
    }
    fake.switch_bin("C:", false);
    assert_eq!(refusal(&mut fake, "C:/src/f1.txt"), NotRecyclable::BinOff);

    // Refused items are in the outcome and the journal, and nothing moved.
    let tree = quiet(&fake);
    let outcome = sent(
        &mut fake,
        &recycle_req(&["C:/src/f1.txt", "E:/stick.txt"]),
        1,
    );
    assert!(!outcome.completed);
    assert_eq!(outcome.refused.len(), 2);
    assert!(fake.batches().is_empty());
    assert_eq!(quiet(&fake), tree);
}

#[test]
fn an_item_without_an_identity_is_refused() {
    let mut fake = fixture_fat();
    fake.write_file("E:/a.txt", b"a".to_vec());
    fake.add_bin("E:", ROOM);
    assert_eq!(
        refusals(&mut fake, &["E:/a.txt"]),
        [("E:/a.txt".to_string(), Refusal::IdentityUnknownDestructive)]
    );
}

#[test]
fn a_batch_that_fills_the_bin_leaves_the_rest_out() {
    let mut fake = fixture();
    for name in ["C:/one.bin", "C:/two.bin", "C:/three.bin"] {
        fake.write_file(name, vec![7; 4_500]);
    }
    let refused = refusals(&mut fake, &["C:/one.bin", "C:/two.bin", "C:/three.bin"]);
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, "C:/three.bin");
}

#[test]
fn an_item_in_a_selected_folder_goes_with_it() {
    let mut fake = fixture();
    let outcome = sent(
        &mut fake,
        &recycle_req(&["C:/src/sub/s1.txt", "C:/src/sub"]),
        1,
    );
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(outcome.recycled, 1);
}

// ---- gate 27: the estimate is stale -------------------------------------------------

#[test]
fn a_bin_that_changes_at_any_moment_costs_nothing() {
    let changes: [fn(&mut FakeFs); 3] = [
        |fake| fake.resize_bin("C:", 30),
        |fake| fake.switch_bin("C:", false),
        |fake| fake.write_file("C:/$Recycle.Bin/$RNEW.bin", vec![0; ROOM as usize]),
    ];
    let mut probe = fixture();
    sent(&mut probe, &everything(), 1);
    for (which, change) in changes.into_iter().enumerate() {
        for n in 1..=probe.calls() {
            let context = format!("change {which} n={n}");
            let mut fake = fixture();
            fake.mutate_at(n, change);
            let outcome = sent(&mut fake, &everything(), 1);
            let mut before = fixture();
            if exists(&fake, "C:/$Recycle.Bin/$RNEW.bin") {
                // The same item in the other world, by the identity it got here.
                let new = info_of(&fake.tree(), "C:/$Recycle.Bin/$RNEW.bin").identity;
                let kept = by_identity(&fake);
                let then = by_identity(&before);
                for (identity, at) in then {
                    assert_eq!(kept[&identity].len(), at.len(), "{context}");
                    assert_eq!(kept[&identity][0].1, at[0].1, "{context}");
                }
                assert!(new.is_some());
            } else {
                assert_all_kept(&fake, &before, &context);
            }
            assert_eq!(
                outcome.recycled + outcome.failed.len() + outcome.refused.len(),
                4,
                "{context}: {outcome:?}"
            );
            assert!(outcome.uncertain.is_empty(), "{context}: {outcome:?}");
            before.disarm();
        }
    }
}

// ---- gate 28: every way a run is cut, and every way the helper fails ------------------

/// Every call fails once, and every call is the last one before the process or the power
/// goes, the bin's own call halfway through its batch included.
fn for_every_break(check: impl Fn(&str, FakeFs, Option<Result<Outcome, RunError>>)) {
    let mut probe = fixture();
    sent(&mut probe, &everything(), 1);
    type Arm = (&'static str, fn(&mut FakeFs, usize));
    let arms: [Arm; 4] = [
        ("fails", FakeFs::fail_at),
        ("power", FakeFs::crash_at),
        ("process", FakeFs::kill_at),
        ("mid batch", FakeFs::kill_mid_copy_at),
    ];
    for (name, arm) in arms {
        for n in 1..=probe.calls() + 1 {
            let mut fake = fixture();
            arm(&mut fake, n);
            let result = send(&mut fake, &everything(), 1);
            fake.disarm();
            let lived = name == "fails";
            check(&format!("{name} n={n}"), fake, lived.then_some(result));
        }
    }
}

#[test]
fn a_broken_run_tells_the_truth_and_loses_nothing() {
    for_every_break(|context, mut fake, result| {
        assert_all_kept(&fake, &fixture(), context);
        // Every ticket in the journal is an item in the bin.
        for (_, ticket) in tickets(&mut fake, 1) {
            let volume = norm(&ticket.original.to_string_lossy())[..2].to_string();
            let place = format!("{volume}/$Recycle.Bin/{}", ticket.payload);
            assert_eq!(
                info_of(&fake.tree(), &place).identity,
                Some(ticket.identity),
                "{context}"
            );
        }
        let Some(Ok(outcome) | Err(RunError::Stopped(outcome))) =
            result.map(|result| result.map(Box::new))
        else {
            return;
        };
        let in_bin = fake.in_the_bin("C:").len() + fake.in_the_bin("D:").len() - 1;
        assert_eq!(outcome.recycled, in_bin, "{context}: {outcome:?}");
        for failed in &outcome.failed {
            let path = norm(&failed.path.to_string_lossy());
            assert!(
                exists(&fake, &path)
                    || outcome.uncertain.contains(&failed.path)
                    || failed.reason.starts_with("journal:"),
                "{context}: {failed:?}"
            );
        }
    });
}

#[test]
fn a_broken_run_resumes_to_the_end_and_undoes_from_there() {
    for_every_break(|context, mut fake, _| {
        let report = match recover::reconcile(&mut fake, &journal(1)) {
            Ok(report) => report,
            Err(recover::RecoverError::NoJournal) => return,
            Err(error) => panic!("{context}: {error}"),
        };
        // Looking changes nothing, and looking again says the same.
        assert_eq!(
            recover::reconcile(&mut fake, &journal(1)).as_ref(),
            Ok(&report),
            "{context}"
        );
        let refused = report.refused.len();
        let outcome = resumed(&mut fake, 1, 2);
        assert_all_kept(&fake, &fixture(), context);
        assert_eq!(outcome.failed, [], "{context}");
        assert!(outcome.uncertain.is_empty(), "{context}");
        assert_eq!(tickets(&mut fake, 2).len(), 4 - refused, "{context}");
        // The bin has each item once.
        let in_bin = fake.in_the_bin("C:").len() + fake.in_the_bin("D:").len() - 1;
        assert_eq!(in_bin, 4 - refused, "{context}");
        // The first journal has nothing more to say.
        assert!(
            matches!(
                recover::reconcile(&mut fake, &journal(1)),
                Err(recover::RecoverError::TakenOver { .. })
            ),
            "{context}"
        );
        let back = undone(&mut fake, 2, 3);
        assert!(back.completed, "{context}: {back:?}");
        assert_same(&fake, &fixture(), context);
    });
}

#[test]
fn a_broken_run_undoes_to_the_start() {
    for_every_break(|context, mut fake, _| {
        match undo::undo(&mut fake, &journal(1), &journal(2), t0()) {
            Ok(back) => assert!(back.completed, "{context}: {back:?}"),
            Err(UndoError::NothingToUndo(_) | UndoError::Journal(_)) => {}
            Err(error) => panic!("{context}: {error}"),
        }
        assert_same(&fake, &fixture(), context);
    });
}

#[test]
fn an_undo_broken_anywhere_is_finished_by_another_one() {
    let mut probe = fixture();
    sent(&mut probe, &everything(), 1);
    let begin = probe.calls();
    undone(&mut probe, 1, 2);
    for (name, arm) in [
        ("fails", FakeFs::fail_at as fn(&mut FakeFs, usize)),
        ("power", FakeFs::crash_at),
        ("process", FakeFs::kill_at),
    ] {
        for n in begin + 1..=probe.calls() {
            let context = format!("{name} n={n}");
            let mut fake = fixture();
            sent(&mut fake, &everything(), 1);
            arm(&mut fake, n);
            let _ = undo::undo(&mut fake, &journal(1), &journal(2), t0());
            fake.disarm();
            assert_all_kept(&fake, &fixture(), &context);
            let back = undone(&mut fake, 1, 3);
            assert!(back.completed, "{context}: {back:?}");
            // A bin record that could not be removed may stay, as Windows leaves its own.
            let left: Vec<_> = quiet(&fake)
                .into_iter()
                .filter(|info| !quiet(&fixture()).contains(info))
                .collect();
            assert!(
                left.iter()
                    .all(|info| info.path.contains("/$Recycle.Bin/$I")),
                "{context}: {left:?}"
            );
            assert!(left.is_empty(), "{context}: {left:?}");
        }
    }
}

#[test]
fn an_unanswered_batch_is_looked_for_and_never_sent_again() {
    for (trouble, moved) in [
        (BinTrouble::HangsBefore, false),
        (BinTrouble::HangsAfter, true),
    ] {
        let mut fake = fixture();
        fake.bin_does("C:/src/sub", trouble);
        let outcome = sent(&mut fake, &everything(), 1);
        assert_all_kept(&fake, &fixture(), "after the timeout");
        // The one batch, and no second try with what was in it or after it.
        assert_eq!(fake.batches().len(), 1, "{trouble:?}");
        assert_eq!(outcome.recycled, 1 + usize::from(moved), "{outcome:?}");
        assert_eq!(exists(&fake, "C:/src/sub"), !moved);
        assert!(outcome.uncertain.is_empty(), "{outcome:?}");
        assert!(!outcome.completed);
        let outcome = resumed(&mut fake, 1, 2);
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(tickets(&mut fake, 2).len(), 4);
        assert!(undone(&mut fake, 2, 3).completed);
        assert_same(&fake, &fixture(), "after the undo");
    }
}

#[test]
fn an_item_the_helper_may_still_move_stays_unknown_until_it_is_seen() {
    let mut fake = fixture();
    fake.bin_does("C:/src/f1.txt", BinTrouble::Lingers);
    let outcome = sent(&mut fake, &recycle_req(&["C:/src/f1.txt"]), 1);
    assert_eq!(outcome.uncertain, [PathBuf::from("C:/src/f1.txt")]);
    assert!(exists(&fake, "C:/src/f1.txt"));
    fake.late_recycle("C:/src/f1.txt");
    let found = recover::reconcile(&mut fake, &journal(1)).expect("the journal reads");
    assert_eq!(found.steps[0].verdict, StepVerdict::CompleteSurvivor);
    let outcome = resumed(&mut fake, 1, 2);
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(fake.batches().len(), 1);
    assert!(undone(&mut fake, 2, 3).completed);
    assert_same(&fake, &fixture(), "after the undo");
}

#[test]
fn a_permanent_delete_in_disguise_is_reported_and_ends_the_volume() {
    let mut fake = fixture();
    fake.bin_does("C:/src/f1.txt", BinTrouble::Destroys);
    let outcome = sent(&mut fake, &everything(), 1);
    assert_eq!(outcome.uncertain, [PathBuf::from("C:/src/f1.txt")]);
    assert!(!outcome.completed);
    // Nothing else of that volume was sent. The other one's item was.
    assert!(exists(&fake, "C:/src/sub") && exists(&fake, "C:/other/f1.txt"));
    assert_eq!(outcome.recycled, 1);
    assert!(!exists(&fake, "D:/far.txt"));
    // It stays unknown, for a recovery and for an undo.
    let found = recover::reconcile(&mut fake, &journal(1)).expect("the journal reads");
    assert!(matches!(
        found.steps[0].verdict,
        StepVerdict::Uncertain { .. }
    ));
    let back = undone(&mut fake, 1, 2);
    assert!(!back.completed);
    assert_eq!(back.kept_reasons().len(), 1);
    assert_eq!(back.restored, 1);
}

#[test]
fn a_failure_that_moved_the_item_all_the_same_is_found_out() {
    for lie in [
        BinTrouble::LiesAboutFailing,
        BinTrouble::LiesAboutNotStarting,
    ] {
        for path in ["C:/src/f1.txt", "C:/src/sub"] {
            let mut fake = fixture();
            fake.bin_does(path, lie);
            let outcome = sent(&mut fake, &everything(), 1);
            assert!(outcome.completed, "{lie:?} {path}: {outcome:?}");
            assert_eq!(tickets(&mut fake, 1).len(), 4);
        }
    }
}

#[test]
fn a_folder_whose_name_changed_its_case_is_still_the_place() {
    let mut fake = fixture();
    sent(&mut fake, &recycle_req(&["C:/src/sub/s1.txt"]), 1);
    fake.rename_noreplace(Path::new("C:/src/sub"), Path::new("C:/src/SUB"))
        .expect("another case is free");
    let back = undone(&mut fake, 1, 2);
    assert!(back.completed, "{back:?}");
    assert_eq!(contents_at(&fake, "C:/src/SUB/s1.txt"), b"gamma");
}

#[test]
fn a_refused_item_stays_and_the_ones_behind_it_go() {
    let mut fake = fixture();
    let names: Vec<String> = (0..40).map(|n| format!("C:/many/{n:02}.txt")).collect();
    for name in &names {
        fake.write_file(name, name.clone().into_bytes());
    }
    let request = recycle_req(&names.iter().map(String::as_str).collect::<Vec<_>>());
    fake.bin_does(&names[3], BinTrouble::Refuses);
    let outcome = sent(&mut fake, &request, 1);
    assert_eq!(fake.batches(), [16, 16, 16, 4]);
    assert_eq!(outcome.recycled, 39, "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].reason, "the file is in use");
    assert!(exists(&fake, &names[3]));
    // It is not recorded as in doubt: an undo has nothing to say about it.
    let back = undone(&mut fake, 1, 2);
    assert!(back.completed, "{back:?}");
    assert_eq!(back.restored, 39);
}

#[test]
fn a_cancel_ends_the_run_between_two_batches() {
    let mut fake = fixture();
    let names: Vec<String> = (0..20).map(|n| format!("C:/many/{n:02}.txt")).collect();
    for name in &names {
        fake.write_file(name, name.clone().into_bytes());
    }
    let request = recycle_req(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let mut control = CancelAfter { from: 2, seen: 0 };
    let outcome = Engine::new(&mut fake)
        .execute_request(
            &request,
            &Decisions::default(),
            &journal(1),
            t0(),
            &mut control,
        )
        .expect("a cancel is no error");
    assert!(outcome.cancelled && !outcome.completed);
    assert_eq!(outcome.recycled, 16);
    assert!(exists(&fake, &names[16]));
    let back = undone(&mut fake, 1, 2);
    assert!(back.completed, "{back:?}");
    assert_eq!(back.restored, 16);
}

#[test]
fn another_file_under_the_name_is_not_deleted() {
    let mut probe = fixture();
    sent(&mut probe, &recycle_req(&["C:/src/f1.txt"]), 1);
    let clean = probe.calls();
    let mut kept = 0;
    for n in 1..=clean {
        let mut fake = fixture();
        fake.mutate_at(n, |fake| {
            fake.replace_file("C:/src/f1.txt", b"new".to_vec())
        });
        let outcome = sent(&mut fake, &recycle_req(&["C:/src/f1.txt"]), 1);
        match fake.contents(Path::new("C:/src/f1.txt")) {
            Some(content) => {
                assert_eq!(content, b"new", "n={n}");
                // The one that was selected is gone by the owner's own hand.
                assert!(!outcome.completed || n == 1, "n={n}: {outcome:?}");
                kept += 1;
            }
            // Swapped before the plan saw it, or no longer there to swap.
            None => assert!(outcome.completed, "n={n}: {outcome:?}"),
        }
    }
    assert!(kept > 0, "no swap landed between the plan and the call");
}

// ---- gates 29 and 30, and the rest of undo ------------------------------------------

#[test]
fn two_items_of_one_name_go_back_to_their_own_places_after_a_restart() {
    let mut fake = fixture();
    sent(
        &mut fake,
        &recycle_req(&["C:/src/f1.txt", "C:/other/f1.txt"]),
        1,
    );
    fake.kill();
    fake.disarm();
    let back = undone(&mut fake, 1, 2);
    assert!(back.completed, "{back:?}");
    assert_same(&fake, &fixture(), "after the undo");
}

#[test]
fn an_item_deleted_twice_under_one_name_comes_back_as_itself() {
    let mut fake = fixture();
    sent(&mut fake, &recycle_req(&["C:/src/f1.txt"]), 1);
    fake.write_file("C:/src/f1.txt", b"the second one".to_vec());
    sent(&mut fake, &recycle_req(&["C:/src/f1.txt"]), 2);
    // The older delete is undone first: its own item, not the newer one of that name.
    assert!(undone(&mut fake, 1, 3).completed);
    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha");
    let second = undone(&mut fake, 2, 4);
    assert!(!second.completed);
    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"alpha");
    assert_eq!(fake.in_the_bin("C:").len(), 2);
}

#[test]
fn a_taken_name_keeps_its_occupant_and_the_item_stays_in_the_bin() {
    let mut fake = fixture();
    sent(&mut fake, &everything(), 1);
    fake.write_file("C:/src/f1.txt", b"new work".to_vec());
    let back = undone(&mut fake, 1, 2);
    assert!(!back.completed);
    assert_eq!(back.restored, 3);
    assert_eq!(back.kept_reasons()[0].0, PathBuf::from("C:/src/f1.txt"));
    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"new work");
    let (_, ticket) = tickets(&mut fake, 1)
        .into_iter()
        .find(|(step, _)| *step == 0)
        .expect("its ticket");
    // What the conflict sheet does with "keep both".
    let bin = fake.bin().expect("a bin");
    assert_eq!(bin.in_bin(&ticket).ok(), Some(true));
    let taken = bin.restore(&ticket, Path::new("C:/src/f1.txt"));
    assert_eq!(
        taken.expect_err("the name is taken").kind(),
        std::io::ErrorKind::AlreadyExists
    );
    bin.restore(&ticket, Path::new("C:/src/f1 (2).txt"))
        .expect("another name is free");
    assert_eq!(contents_at(&fake, "C:/src/f1 (2).txt"), b"alpha");
}

/// A swap of the name at every call of the undo: nothing is ever replaced.
#[test]
fn an_occupant_that_appears_during_the_undo_survives() {
    let mut probe = fixture();
    sent(&mut probe, &everything(), 1);
    let begin = probe.calls();
    undone(&mut probe, 1, 2);
    for n in begin + 1..=probe.calls() {
        let mut fake = fixture();
        sent(&mut fake, &everything(), 1);
        fake.mutate_at(n, |fake| {
            if !exists(fake, "C:/other/f1.txt") {
                fake.write_file("C:/other/f1.txt", b"new work".to_vec());
            }
        });
        let back = undone(&mut fake, 1, 2);
        let now = contents_at(&fake, "C:/other/f1.txt");
        if now == b"new work" {
            assert!(!back.completed, "n={n}: {back:?}");
            assert_eq!(fake.in_the_bin("C:").len(), 2, "n={n}");
        } else {
            assert_eq!(now, b"the other f1", "n={n}");
            assert!(back.completed, "n={n}: {back:?}");
        }
    }
}

#[test]
fn an_emptied_bin_is_said_plainly() {
    let mut fake = fixture();
    sent(&mut fake, &everything(), 1);
    fake.empty_bin("C:");
    let back = undone(&mut fake, 1, 2);
    assert_eq!(back.restored, 1);
    let reasons = back.kept_reasons();
    assert_eq!(reasons.len(), 3);
    for (_, reason) in reasons {
        assert_eq!(reason, "it is no longer in the Recycle Bin");
    }
}

#[test]
fn a_folder_that_is_gone_is_made_again() {
    let mut fake = fixture();
    sent(&mut fake, &recycle_req(&["C:/src/sub/deep/d1.txt"]), 1);
    sent(&mut fake, &recycle_req(&["C:/src/sub"]), 2);
    let back = undone(&mut fake, 1, 3);
    assert!(back.completed, "{back:?}");
    assert_eq!(contents_at(&fake, "C:/src/sub/deep/d1.txt"), b"delta");
    // The folder itself then finds its name taken, and stays whole in the bin.
    let back = undone(&mut fake, 2, 4);
    assert!(!back.completed);
    assert_eq!(fake.in_the_bin("C:").len(), 2);
}

#[test]
fn nothing_is_restored_through_a_link_that_came_later() {
    let mut fake = fixture();
    sent(&mut fake, &recycle_req(&["C:/src/sub/s1.txt"]), 1);
    fake.create_dir("C:/elsewhere");
    fake.link_over("C:/src/sub", "C:/elsewhere");
    let back = undone(&mut fake, 1, 2);
    assert_eq!(back.restored, 0);
    assert!(back.kept_reasons()[0].1.contains("somewhere else"));
    assert!(!exists(&fake, "C:/elsewhere/s1.txt"));
    assert_eq!(fake.in_the_bin("C:").len(), 2);
}

/// Another hard link of a deleted file is edited: the item comes back with the edit, and
/// the undo says so (gate 13).
#[test]
fn a_change_made_in_the_bin_is_kept_and_reported() {
    let mut fake = fixture();
    sent(&mut fake, &recycle_req(&["C:/src/f1.txt"]), 1);
    let (_, ticket) = tickets(&mut fake, 1).remove(0);
    let place = format!("C:/$Recycle.Bin/{}", ticket.payload);
    fake.overwrite_file(&place, b"edited".to_vec());
    let back = undone(&mut fake, 1, 2);
    assert_eq!(back.restored, 1);
    assert_eq!(back.losses.len(), 1);
    assert!(!back.completed);
    assert_eq!(contents_at(&fake, "C:/src/f1.txt"), b"edited");
}

/// Two names of one file have one identity: only the bin's record tells their items apart.
#[test]
fn two_hard_links_are_found_as_themselves() {
    let mut fake = fixture();
    fake.hard_link("C:/src/f1.txt", "C:/other/alias.txt");
    let request = recycle_req(&["C:/src/f1.txt", "C:/other/alias.txt"]);
    let call = {
        let mut probe = fixture();
        probe.hard_link("C:/src/f1.txt", "C:/other/alias.txt");
        sent(&mut probe, &request, 1);
        (1..=probe.calls())
            .find(|n| {
                let mut fake = fixture();
                fake.hard_link("C:/src/f1.txt", "C:/other/alias.txt");
                fake.kill_at(*n);
                let _ = send(&mut fake, &request, 1);
                fake.in_the_bin("C:").len() == 3
            })
            .expect("the call to the bin")
    };
    fake.kill_at(call);
    let _ = send(&mut fake, &request, 1);
    fake.disarm();
    assert!(tickets(&mut fake, 1).is_empty(), "the answer was lost");
    let back = undone(&mut fake, 1, 2);
    assert!(back.completed, "{back:?}");
    assert!(exists(&fake, "C:/src/f1.txt") && exists(&fake, "C:/other/alias.txt"));
}

#[test]
fn tickets_survive_the_journal() {
    let ticket = bin::BinTicket {
        identity: FileIdentity {
            volume: VolumeId(u64::MAX),
            file: u128::MAX - 5,
        },
        original: PathBuf::from("C:\\a \"b\"\\\u{1F4C4} \"original\":\"x\",ş.txt"),
        payload: "$RABC123.a,b}".to_string(),
        deleted: Some(133_000_000_000_000_001),
    };
    let steps = [Step::Recycle {
        source: ticket.original.clone(),
        source_identity: ticket.identity,
        size: u64::MAX,
        modified: Some(-5),
    }];
    let records = [
        Record::RecycleIntent { step: 0 },
        Record::Recycled {
            step: 0,
            ticket: ticket.clone(),
        },
        Record::RecycleUnknown {
            step: 0,
            reason: "no \"answer\"".to_string(),
        },
        Record::Restored {
            ticket: bin::BinTicket {
                deleted: None,
                ..ticket
            },
        },
    ];
    let mut fake = fixture();
    let mut writer =
        journal::JournalWriter::create(&mut fake, &journal(1), OpKind::Recycle, &[], &steps)
            .expect("a journal");
    for record in &records {
        writer.write_now(&mut fake, record).expect("a line");
    }
    let read = journal_records(&mut fake, &journal(1));
    assert_eq!(
        read[0].record,
        Record::Header {
            kind: OpKind::Recycle
        }
    );
    assert_eq!(
        read[1].record,
        Record::Plan {
            steps: steps.to_vec()
        }
    );
    for (entry, record) in read[2..].iter().zip(&records) {
        assert_eq!(&entry.record, record);
    }
}
