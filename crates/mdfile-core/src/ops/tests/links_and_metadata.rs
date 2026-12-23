//! What a content comparison cannot see: links, folders' own attributes and
//! streams, hard links, attributes a destination drops, and copies the owner
//! edited after a crash. Every scenario here once lost something silently or
//! refused something it should have done.

use super::*;
use crate::ops::recover::{StepVerdict, reconcile};

fn plan_of_request(fake: &mut FakeFs, request: &Request) -> Plan {
    Engine::new(fake).plan(request).expect("the plan builds")
}

fn refusal_of<'a>(plan: &'a Plan, path: &str) -> Option<&'a Refusal> {
    plan.refused
        .iter()
        .find(|item| norm(&item.path.to_string_lossy()) == path)
        .map(|item| &item.refusal)
}

fn present(fake: &FakeFs, path: &str) -> bool {
    fake.tree().iter().any(|info| info.path == path)
}

// ---- links are never walked into ----

/// The worst one: a junction inside a moved folder. Walking into it would copy
/// the target's files and then delete them where they really live.
#[test]
fn a_move_never_walks_into_a_nested_link() {
    for reparse in [Reparse::Junction, Reparse::Symlink, Reparse::Placeholder] {
        let mut fake = fixture_move_cross();
        fake.write_file("C:/precious/keep.txt", b"irreplaceable".to_vec());
        fake.set_link("C:/src/sub/link", reparse, "C:/precious");
        let request = move_req(&["C:/src/sub"], "D:/dst");
        let plan = plan_of_request(&mut fake, &request);
        assert!(
            refusal_of(&plan, "C:/src/sub/link").is_some(),
            "{reparse:?}: the link is listed: {:?}",
            plan.refused
        );
        let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1))
            .expect("the rest of the folder moves");
        assert_eq!(
            contents_at(&fake, "C:/precious/keep.txt"),
            b"irreplaceable".to_vec(),
            "{reparse:?}: the link's target keeps its files"
        );
        assert!(present(&fake, "C:/src/sub/link"), "the link itself stays");
        assert!(!present(&fake, "D:/dst/sub/link"), "nothing was made of it");
        assert_eq!(contents_at(&fake, "D:/dst/sub/s1.txt"), b"gamma".to_vec());
        assert!(
            outcome
                .sources_left
                .iter()
                .any(|left| norm(&left.to_string_lossy()) == "C:/src/sub"),
            "the folder that still holds the link is reported: {outcome:?}"
        );
    }
}

#[test]
fn a_selected_link_is_refused_unless_it_only_moves_on_its_own_volume() {
    let mut fake = fixture_move_cross();
    fake.create_dir("C:/dst");
    fake.write_file("C:/precious/keep.txt", b"irreplaceable".to_vec());
    fake.set_link("C:/link", Reparse::Junction, "C:/precious");
    for request in [
        copy_req(&["C:/link"], "C:/dst"),
        move_req(&["C:/link"], "D:/dst"),
    ] {
        let plan = plan_of_request(&mut fake, &request);
        assert_eq!(
            refusal_of(&plan, "C:/link"),
            Some(&Refusal::Reparse(Reparse::Junction))
        );
        assert!(
            plan.steps.is_empty(),
            "nothing is planned: {:?}",
            plan.steps
        );
    }
    // On its own volume a move is one rename of the link itself.
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/link"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the link moves");
    assert!(outcome.completed && outcome.renamed == 1, "{outcome:?}");
    // Wherever it leads: the link's own volume decides, not its target's.
    fake.set_link("C:/far", Reparse::Junction, "D:/dst");
    let plan = plan_of_request(&mut fake, &move_req(&["C:/far"], "C:/dst"));
    assert!(matches!(plan.steps[..], [Step::Rename { .. }]), "{plan:?}");
    assert_eq!(
        info_of(&fake.tree(), "C:/dst/link").reparse,
        Some(Reparse::Junction)
    );
    assert_eq!(
        contents_at(&fake, "C:/precious/keep.txt"),
        b"irreplaceable".to_vec()
    );
}

#[test]
fn a_placeholder_file_moves_within_its_volume_and_nowhere_else() {
    let mut fake = fixture_move_cross();
    fake.create_dir("C:/dst");
    fake.set_reparse("C:/src/f1.txt", Reparse::Placeholder);
    fake.set_attrs("C:/src/f1.txt", Attrs::PLACEHOLDER);
    let plan = plan_of_request(&mut fake, &move_req(&["C:/src/f1.txt"], "D:/dst"));
    assert_eq!(
        refusal_of(&plan, "C:/src/f1.txt"),
        Some(&Refusal::PlaceholderNeverDownloaded)
    );
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("a rename downloads nothing");
    assert!(outcome.completed && outcome.renamed == 1, "{outcome:?}");
}

#[test]
fn a_destination_that_leads_into_the_source_is_refused() {
    let mut fake = fixture_copy();
    fake.set_link("C:/elsewhere", Reparse::Junction, "C:/src/sub/deep");
    let plan = plan_of_request(&mut fake, &copy_req(&["C:/src"], "C:/elsewhere"));
    assert_eq!(
        refusal_of(&plan, "C:/src"),
        Some(&Refusal::DestinationInsideSource)
    );
}

#[test]
fn a_mount_point_answers_for_the_volume_mounted_there() {
    let mut fake = fixture_fat();
    fake.set_link("C:/stick", Reparse::Junction, "E:/dst");
    let plan = plan_of_request(&mut fake, &copy_req(&["C:/src/f2.txt"], "C:/stick"));
    assert_eq!(plan.losses.len(), 1, "FAT behind the link drops the stream");
    let plan = plan_of_request(&mut fake, &move_req(&["C:/src/f2.txt"], "C:/stick"));
    assert_eq!(
        refusal_of(&plan, "C:/src/f2.txt"),
        Some(&Refusal::StreamsNotStorable),
        "a move onto it is not a same-volume rename"
    );
}

#[test]
fn a_folder_never_merges_into_a_link() {
    let mut fake = fixture_move_cross();
    fake.create_dir("C:/other");
    fake.set_link("D:/dst/sub", Reparse::Junction, "C:/other");
    let request = move_req(&["C:/src/sub"], "D:/dst");
    let plan = plan_of_request(&mut fake, &request);
    assert_eq!(
        refusal_of(&plan, "C:/src/sub"),
        Some(&Refusal::DestinationIsLink)
    );
    assert!(plan.steps.is_empty());

    // The link appears after planning: the step fails, its children with it.
    let mut fake = fixture_move_cross();
    fake.create_dir("C:/other");
    let plan = plan_of_request(&mut fake, &request);
    fake.set_link("D:/dst/sub", Reparse::Junction, "C:/other");
    let before = tree_under(&fake.tree(), "C:/src");
    let outcome = Engine::new(&mut fake)
        .execute(
            &plan,
            &skip_decisions(),
            &journal(1),
            t0(),
            &mut run::RunAll,
        )
        .expect("the run reports instead of writing");
    assert!(!outcome.completed && outcome.copied == 0, "{outcome:?}");
    assert_eq!(tree_under(&fake.tree(), "C:/src"), before);
    assert_eq!(tree_under(&fake.tree(), "C:/other").len(), 1);
}

// ---- streams and attributes ----

/// An enumeration cannot report streams, so the planner has to ask for them
/// wherever the destination would drop them.
#[test]
fn a_nested_files_streams_are_seen_before_fat_drops_them() {
    let mut fake = fixture_fat();
    fake.add_stream("C:/src/sub/deep/d1.txt", "note", b"mine".to_vec());
    let request = move_req(&["C:/src/sub"], "E:/dst");
    let plan = plan_of_request(&mut fake, &request);
    assert_eq!(
        refusal_of(&plan, "C:/src/sub/deep/d1.txt"),
        Some(&Refusal::StreamsNotStorable)
    );
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("the rest moves");
    assert_eq!(
        info_of(&fake.tree(), "C:/src/sub/deep/d1.txt").stream_count,
        1
    );

    let mut fake = fixture_fat();
    fake.add_stream("C:/src/sub/deep/d1.txt", "note", b"mine".to_vec());
    let plan = plan_of_request(&mut fake, &copy_req(&["C:/src/sub"], "E:/dst"));
    assert!(
        plan.losses
            .iter()
            .any(|loss| norm(&loss.path.to_string_lossy()) == "C:/src/sub/deep/d1.txt"),
        "the copy says what it leaves behind: {:?}",
        plan.losses
    );
}

#[test]
fn a_folders_own_streams_stop_its_move_and_are_listed_by_a_copy() {
    let mut fake = fixture_move_cross();
    fake.add_stream("C:/src/sub/deep", "tag", b"red".to_vec());
    let request = move_req(&["C:/src/sub"], "D:/dst");
    let plan = plan_of_request(&mut fake, &request);
    assert_eq!(
        refusal_of(&plan, "C:/src/sub/deep"),
        Some(&Refusal::FolderStreamsNotCopied)
    );
    do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("the rest moves");
    assert_eq!(info_of(&fake.tree(), "C:/src/sub/deep").stream_count, 1);
    assert_eq!(contents_at(&fake, "C:/src/sub/deep/d1.txt"), b"delta");

    let plan = plan_of_request(&mut fake, &copy_req(&["C:/src/sub"], "D:/dst"));
    assert!(
        plan.losses
            .iter()
            .any(|loss| norm(&loss.path.to_string_lossy()) == "C:/src/sub/deep")
    );
}

#[test]
fn folder_attributes_travel_and_come_back() {
    let mut fake = fixture_move_cross();
    fake.set_attrs("C:/src/empty", Attrs::SYSTEM);
    let removed = ["C:/src/sub", "C:/src/sub/deep", "C:/src/empty"].map(norm);
    let before = without_working_dates(
        &without_identity(&tree_under(&fake.tree(), "C:/src")),
        &removed,
    );
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/sub", "C:/src/empty"], "D:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the folders move");
    assert!(outcome.completed, "{outcome:?}");
    let tree = fake.tree();
    assert!(
        info_of(&tree, "D:/dst/sub").attrs.contains(Attrs::HIDDEN)
            && info_of(&tree, "D:/dst/sub/deep")
                .attrs
                .contains(Attrs::READONLY)
            && info_of(&tree, "D:/dst/empty").attrs.contains(Attrs::SYSTEM)
    );
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert!(
        undone.completed && undone.kept.is_empty(),
        "nothing is left over: {undone:?}"
    );
    assert_eq!(
        without_working_dates(
            &without_identity(&tree_under(&fake.tree(), "C:/src")),
            &removed
        ),
        before,
        "every folder is back with its dates and attributes, the empty one too"
    );
}

/// A share that cannot keep an attribute: the move keeps the original.
#[test]
fn a_move_keeps_the_source_when_the_copy_lost_an_attribute() {
    let request = move_req(&["C:/src/sub/s1.txt"], "D:/dst");
    let mut fake = fixture_move_cross();
    fake.lose_attrs_on_copy("D:", Attrs::READONLY);
    let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it reports");
    assert!(!outcome.completed && outcome.deleted_sources == 0);
    assert!(
        outcome
            .failed
            .iter()
            .any(|failed| failed.reason.contains("read-only")),
        "{outcome:?}"
    );
    assert_eq!(contents_at(&fake, "C:/src/sub/s1.txt"), b"gamma".to_vec());

    // Undo is a move too: the way back must not lose it either.
    let mut fake = fixture_move_cross();
    let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it moves");
    assert!(outcome.completed);
    fake.lose_attrs_on_copy("C:", Attrs::READONLY);
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo reports");
    assert!(!undone.completed && undone.restored == 0, "{undone:?}");
    assert_eq!(contents_at(&fake, "D:/dst/s1.txt"), b"gamma".to_vec());
}

/// The same rule after a crash: resume re-proves the copy, attributes included,
/// on every crash point before it deletes the source.
#[test]
fn resume_keeps_the_source_when_the_copy_lost_an_attribute() {
    let request = move_req(&["C:/src/sub/s1.txt"], "D:/dst");
    let mut probe = fixture_move_cross();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let mut resumed = 0;
    for k in 1..probe.remove_via_calls()[0] {
        let mut fake = fixture_move_cross();
        fake.crash_at(k);
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        fake.disarm();
        if fake.contents(Path::new("D:/dst/s1.txt")).is_none() {
            continue;
        }
        // The crash left the copy; something cleared its attribute since.
        fake.set_attrs("D:/dst/s1.txt", Attrs::default());
        fake.lose_attrs_on_copy("D:", Attrs::READONLY);
        let Ok(reconciliation) = reconcile(&mut fake, &journal(1)) else {
            continue;
        };
        let _ = Engine::new(&mut fake).resume(
            &reconciliation,
            &journal(2),
            &skip_decisions(),
            true,
            t0(),
            &mut run::RunAll,
        );
        // Also with the permission to delete on record: it was given for the copy as it
        // was, and the attribute is gone from the only copy that would be left.
        resumed += 1;
        assert_eq!(
            fake.contents(Path::new("C:/src/sub/s1.txt")),
            Some(b"gamma".to_vec()),
            "k={k}: the source stays"
        );
    }
    assert!(resumed > 0, "the sweep reached the cells it is about");
}

// ---- names and hard links ----

#[test]
fn a_case_only_rename_is_known_by_the_entry_not_by_ascii() {
    let mut fake = fixture_move_same();
    fake.write_file("C:/src/Ödev.txt", b"x".to_vec());
    let request = Request::Rename {
        path: PathBuf::from("C:/src/Ödev.txt"),
        new_name: "ödev.txt".to_string(),
    };
    let plan = plan_of_request(&mut fake, &request);
    assert!(plan.conflicts.is_empty(), "{:?}", plan.conflicts);
    let outcome = do_run(&mut fake, &request, &skip_decisions(), &journal(1)).expect("it renames");
    assert!(outcome.completed, "{outcome:?}");
    assert!(present(&fake, "C:/src/ödev.txt") && !present(&fake, "C:/src/Ödev.txt"));
}

#[test]
fn a_typed_name_stays_one_name_in_its_folder() {
    for name in [
        "",
        ".",
        "..",
        "sub/x",
        "sub\\x",
        "C:x",
        "f1.txt:note",
        "a*",
        "a?",
        "a\"",
        "a ",
        "a.",
        "a\u{1}",
    ] {
        let mut fake = fixture_move_same();
        let mut engine = Engine::new(&mut fake);
        for request in [
            Request::Rename {
                path: PathBuf::from("C:/src/f1.txt"),
                new_name: name.to_string(),
            },
            Request::NewFolder {
                parent: PathBuf::from("C:/dst"),
                name: name.to_string(),
            },
        ] {
            assert_eq!(
                engine.plan(&request),
                Err(PlanError::NameNotAllowed(name.to_string())),
                "{name:?}"
            );
        }
    }
}

/// FAT and some shares give files no identity. Copying there works, and undo takes
/// back only what it can prove by content.
#[test]
fn a_copy_to_a_volume_without_identities_completes() {
    let mut fake = fixture_opaque();
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/sub"], "N:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the copy runs");
    assert!(outcome.completed, "{outcome:?}");
    assert!(outcome.uncertain.is_empty(), "{outcome:?}");
    assert!(
        !journal_records(&mut fake, &journal(1))
            .iter()
            .any(|entry| matches!(&entry.record, Record::DestIdentity { .. }))
    );
    fake.overwrite_file("N:/dst/sub/s1.txt", b"edited".to_vec());
    let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("undo runs");
    assert_eq!(contents_at(&fake, "N:/dst/sub/s1.txt"), b"edited".to_vec());
    assert!(!undone.kept.is_empty(), "{undone:?}");
}

#[test]
fn hard_links_inside_a_folder_are_files_of_their_own() {
    let fixture = || {
        let mut fake = fixture_move_cross();
        fake.write_file("C:/src/pack/one.txt", b"shared".to_vec());
        fake.hard_link("C:/src/pack/one.txt", "C:/src/pack/two.txt");
        fake
    };
    let mut fake = fixture();
    let outcome = do_run(
        &mut fake,
        &copy_req(&["C:/src/pack"], "D:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("it copies");
    assert!(outcome.completed && outcome.copied == 2, "{outcome:?}");

    let mut fake = fixture();
    let outcome = do_run(
        &mut fake,
        &move_req(&["C:/src/pack"], "D:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("it moves");
    assert!(outcome.completed && outcome.copied == 2, "{outcome:?}");
    assert_eq!(contents_at(&fake, "D:/dst/pack/one.txt"), b"shared");
    assert_eq!(contents_at(&fake, "D:/dst/pack/two.txt"), b"shared");
    assert!(!present(&fake, "C:/src/pack"));

    // Selected beside the folder, the second name is a file of its own as well.
    let mut fake = fixture();
    fake.hard_link("C:/src/pack/one.txt", "C:/src/three.txt");
    let plan = plan_of_request(
        &mut fake,
        &copy_req(&["C:/src/pack", "C:/src/three.txt"], "D:/dst"),
    );
    assert!(plan.refused.is_empty(), "{:?}", plan.refused);
    // A file inside the selected folder is still covered by it.
    let plan = plan_of_request(
        &mut fake,
        &copy_req(&["C:/src/pack", "C:/src/pack/two.txt"], "D:/dst"),
    );
    assert!(matches!(
        refusal_of(&plan, "C:/src/pack/two.txt"),
        Some(Refusal::CoveredBySelectedParent { .. })
    ));
}

// ---- recovery ----

/// The copy finished, the PC crashed, and the owner worked in the copy before
/// mdfile came back. Redoing the copy would throw that work away.
#[test]
fn a_finished_copy_the_owner_edited_is_kept() {
    let mut fake = fixture_copy();
    do_run(
        &mut fake,
        &copy_req(&["C:/src/f1.txt"], "C:/dst"),
        &skip_decisions(),
        &journal(1),
    )
    .expect("the copy finishes");
    fake.crash();
    fake.disarm();
    // The power cut alone: never flushed, so the content is gone but the date is
    // the source's. That one is ours to redo.
    let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
    assert_eq!(report.steps[0].verdict, StepVerdict::OursIncomplete);

    fake.overwrite_file("C:/dst/f1.txt", b"the owner's work".to_vec());
    fake.set_times(
        "C:/dst/f1.txt",
        Times {
            created: 1_000,
            modified: 9_000,
        },
    );
    let report = reconcile(&mut fake, &journal(1)).expect("it reconciles");
    assert!(
        matches!(report.steps[0].verdict, StepVerdict::Uncertain { .. }),
        "{:?}",
        report.steps[0].verdict
    );
    let outcome = Engine::new(&mut fake)
        .resume(
            &report,
            &journal(2),
            &skip_decisions(),
            true,
            t0(),
            &mut run::RunAll,
        )
        .expect("resume reports");
    assert!(!outcome.completed);
    assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"the owner's work");
}

/// A resumed job's journal keeps the ownership proof, so undoing it recognises a
/// different file with the same content as not its own.
#[test]
fn a_resumed_journal_keeps_each_copys_identity() {
    let request = copy_req(&["C:/src/f1.txt", "C:/src/sub/s1.txt"], "C:/dst");
    let mut probe = fixture_copy();
    do_run(&mut probe, &request, &skip_decisions(), &journal(1)).expect("the clean run");
    let mut proven = 0;
    let cuts = [FakeFs::crash_at, FakeFs::kill_at];
    for (cut, k) in cuts
        .into_iter()
        .flat_map(|cut| (1..=probe.calls()).map(move |k| (cut, k)))
    {
        let mut fake = fixture_copy();
        cut(&mut fake, k);
        let _ = do_run(&mut fake, &request, &skip_decisions(), &journal(1));
        fake.disarm();
        // As if the buffers had reached the disk: the copies stand whole.
        for (path, content) in [("C:/dst/f1.txt", "alpha"), ("C:/dst/s1.txt", "gamma")] {
            if fake.contents(Path::new(path)).is_some() {
                let times = info_of(&fake.tree(), path).times;
                fake.overwrite_file(path, content.as_bytes().to_vec());
                fake.set_times(path, times);
            }
        }
        let Ok(reconciliation) = reconcile(&mut fake, &journal(1)) else {
            continue;
        };
        let accounted = reconciliation
            .steps
            .iter()
            .any(|found| found.verdict == StepVerdict::Completed);
        let outcome = Engine::new(&mut fake)
            .resume(
                &reconciliation,
                &journal(2),
                &skip_decisions(),
                true,
                t0(),
                &mut run::RunAll,
            )
            .expect("resume runs");
        assert!(outcome.completed, "k={k}: {outcome:?}");
        let records = journal_records(&mut fake, &journal(2));
        for (step, path) in [(0, "C:/dst/f1.txt"), (1, "C:/dst/s1.txt")] {
            let recorded = records.iter().rev().find_map(|entry| match &entry.record {
                Record::DestIdentity { step: s, identity } if *s == step => Some(*identity),
                _ => None,
            });
            // A file it only accepted is nobody's in particular.
            let accepted = records.iter().any(
                |entry| matches!(&entry.record, Record::Accepted { step: s, .. } if *s == step),
            );
            assert!(
                accepted || recorded == info_of(&fake.tree(), path).identity,
                "k={k}: {path}"
            );
        }
        proven += usize::from(accounted);
        // Another file with the very same content took the name.
        fake.replace_file("C:/dst/f1.txt", b"alpha".to_vec());
        let undone = undo::undo(&mut fake, &journal(2), &journal(3), t0()).expect("undo runs");
        assert!(
            undone
                .kept_reasons()
                .iter()
                .any(|(path, _)| norm(&path.to_string_lossy()) == "C:/dst/f1.txt"),
            "k={k}: {undone:?}"
        );
        assert_eq!(contents_at(&fake, "C:/dst/f1.txt"), b"alpha");
    }
    assert!(proven > 3, "recorded copies were swept: {proven}");
}

/// On one volume, too, a folder merges into one of its name (PLAN §3.8). What is left of the
/// source is gone, and undo makes it again as it was.
#[test]
fn a_folder_moved_onto_its_namesake_merges_on_one_volume() {
    let fixture = || {
        let mut fake = fixture_move_same();
        fake.write_file("C:/dst/sub/deep/d2.txt", b"was there".to_vec());
        fake.write_file("C:/dst/sub/s1.txt", b"the owner's s1".to_vec());
        fake
    };
    let request = move_req(&["C:/src/sub"], "C:/dst");
    let start = tree_without_journal(&fixture().tree());
    for (choice, skipped) in [(ConflictChoice::Skip, 1), (ConflictChoice::KeepBoth, 0)] {
        let mut fake = fixture();
        let plan = Engine::new(&mut fake).plan(&request).expect("it plans");
        assert_eq!(plan.conflicts.len(), 1, "only the files: {plan:?}");
        assert!(!plan.conflicts[0].existing_is_dir);
        let outcome =
            do_run(&mut fake, &request, &choice_decisions(choice), &journal(1)).expect("it runs");
        assert_eq!(outcome.skipped.len(), skipped, "{outcome:?}");
        assert_eq!(outcome.completed, skipped == 0, "{outcome:?}");
        assert_eq!(contents_at(&fake, "C:/dst/sub/s1.txt"), b"the owner's s1");
        assert_eq!(contents_at(&fake, "C:/dst/sub/deep/d1.txt"), b"delta");
        assert_eq!(contents_at(&fake, "C:/dst/sub/deep/d2.txt"), b"was there");
        let left = tree_under(&fake.tree(), "C:/src/sub").len();
        assert_eq!(
            left,
            2 * skipped,
            "the folder stays while something is in it"
        );
        let undone = undo::undo(&mut fake, &journal(1), &journal(2), t0()).expect("it undoes");
        assert!(undone.completed, "{undone:?}");
        let restored = ["C:/src/sub".to_string(), "C:/src/sub/deep".to_string()];
        let quiet =
            |tree: &[fake::FakePathInfo]| without_identity(&without_working_dates(tree, &restored));
        assert_eq!(
            quiet(&tree_without_journal(&fake.tree())),
            quiet(&start),
            "{choice:?}"
        );
    }

    // A folder that is a link is neither filled nor emptied.
    let mut fake = fixture_move_same();
    fake.create_dir("C:/elsewhere");
    fake.set_link("C:/dst/sub", fs::Reparse::Junction, "C:/elsewhere");
    let plan = Engine::new(&mut fake).plan(&request).expect("it plans");
    assert!(
        matches!(&plan.steps[..], [Step::Rename { .. }]) && plan.conflicts.len() == 1,
        "{plan:?}"
    );
}
