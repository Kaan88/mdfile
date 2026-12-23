use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mdfile_core::listing::{
    CompactView, Generation, ListingErrorKind, LoadStage, PaneListing, PanePhase, WatchStatus,
};
use mdfile_core::location::{FolderPath, Location, PathRoot};
use mdfile_core::net::NetServices;
use mdfile_core::sidebar::DriveUpdate;
use mdfile_core::treelist::{Row, Status};
use mdshared_app::dirlist::{Change, Column, Kind, ReparseKind, Sort};
use mdshared_app::dirwatch::Signal;

use super::harness::{
    FakeBranchFactory, PreparedTreeFixture, SyntheticEntry, SyntheticSource, at_ms, at_secs,
    ready_root,
};
use super::{
    BranchFailureKind, BranchStatus, BranchWake, ExpandOutcome, ExpandReject, IneligibleReason,
    RealTreeRuntime, RetryOutcome, RootSnapshot, ScopeId, TreeLimits, TreeRuntime,
};

fn row_names(proj: &mdfile_core::treelist::Projection<'_>) -> Vec<(usize, String)> {
    (0..proj.len())
        .map(|i| match proj.row(i).expect("row in bounds") {
            Row::Entry {
                entry,
                depth,
                expanded,
                ..
            } => (
                depth,
                format!(
                    "{}{}",
                    entry.name.to_string_lossy(),
                    if expanded { " [expanded]" } else { "" }
                ),
            ),
            Row::Status {
                depth,
                status: Status::Loading,
                ..
            } => (depth, "<loading>".to_owned()),
            Row::Status {
                depth,
                status: Status::Failed(msg),
                ..
            } => (depth, format!("<failed: {msg}>")),
        })
        .collect()
}

fn root_pane_with_snapshot(
    env: &std::rc::Rc<std::cell::RefCell<super::harness::SharedFakeEnv>>,
    folder: &FolderPath,
    snap: mdfile_core::listing::Snapshot,
    now: Instant,
) -> PaneListing<
    super::harness::FakeReader,
    super::harness::FakeWatcher,
    super::harness::FakeReachability,
> {
    let mut factory = FakeBranchFactory {
        env: std::rc::Rc::clone(env),
        created_wakes: Vec::new(),
    };
    let mut pane = super::BranchFactory::create_branch(
        &mut factory,
        BranchWake {
            scope_id: ScopeId(0),
            branch_id: super::BranchId(0),
        },
    );
    let _ = pane.navigate(Location::folder(folder.clone()), now);
    let read = env
        .borrow()
        .latest_read_for(&folder.to_path_buf())
        .expect("root read started");
    read.complete_ok(snap);
    let _ = pane.poll(now);
    let _ = env.borrow().drain_wakes();
    assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
    pane
}

// ---------------------------------------------------------------------------
// 1. Projection over ready snapshots, typed Loading/Failed, ordering & remap
// ---------------------------------------------------------------------------

#[test]
fn projection_preserves_ordering_across_ready_loading_failed_and_sort_changes() {
    let fx = PreparedTreeFixture::new("proj-order");
    fx.create_dir(&["alpha"]);
    fx.create_dir(&["alpha", "nested"]);
    fx.create_file(&["alpha", "nested", "deep.txt"], b"deep");
    fx.create_file(&["alpha", "a_file.txt"], b"a");
    fx.create_dir(&["denied"]);
    fx.create_file(&["readme.md"], b"hi");

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let alpha_snap = fx.snapshot(&["alpha"], view.clone());
    let nested_snap = fx.snapshot(&["alpha", "nested"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root_pane = root_pane_with_snapshot(&env, fx.root_folder(), root_snap, at_ms(0));

    // Syncing root arms ZERO branches automatically (no automatic Expand all).
    let upd = rt.sync_root_pane(Some(&root_pane), at_ms(10));
    assert!(upd.changed);
    assert_eq!(rt.branch_count(), 0);
    assert_eq!(env.borrow().reads_for(&fx.path(&["alpha"])).len(), 0);

    let proj0 = rt.projection_for_pane(&root_pane).expect("root projection");
    assert_eq!(
        row_names(&proj0),
        vec![
            (0, "alpha".to_owned()),
            (0, "denied".to_owned()),
            (0, "readme.md".to_owned()),
        ]
    );
    drop(proj0);

    // Explicitly expand `alpha`: shows Branch::Loading before completion.
    let ExpandOutcome::Expanded {
        branch_id: alpha_id,
        queued: false,
    } = rt.expand_for_pane(&root_pane, &fx.path(&["alpha"]), at_ms(20))
    else {
        panic!("expected immediate expansion of alpha");
    };
    assert_eq!(
        rt.branch_status(&fx.path(&["alpha"])),
        Some(BranchStatus::Loading {
            stage: LoadStage::Quiet
        })
    );
    let proj_loading = rt.projection_for_pane(&root_pane).expect("loading proj");
    assert_eq!(
        row_names(&proj_loading),
        vec![
            (0, "alpha [expanded]".to_owned()),
            (1, "<loading>".to_owned()),
            (0, "denied".to_owned()),
            (0, "readme.md".to_owned()),
        ]
    );
    drop(proj_loading);

    // Expanding a child of `alpha` while `alpha` is still Loading is rejected.
    assert_eq!(
        rt.expand_for_pane(&root_pane, &fx.path(&["alpha", "nested"]), at_ms(25)),
        ExpandOutcome::Rejected(ExpandReject::ParentNotVisible)
    );
    assert_eq!(
        env.borrow().reads_for(&fx.path(&["alpha", "nested"])).len(),
        0
    );

    // Complete `alpha` read and deliver its targeted wake.
    let alpha_read = env
        .borrow()
        .latest_read_for(&fx.path(&["alpha"]))
        .expect("alpha read");
    alpha_read.complete_ok(alpha_snap);
    let wake = env.borrow().pop_wake().expect("alpha wake");
    assert_eq!(wake.branch_id, alpha_id);
    let root_snap_ref = RootSnapshot::from_pane(&root_pane).unwrap();
    let upd = rt.poll_wake(wake, Some(&root_snap_ref), at_ms(30));
    assert!(upd.changed);
    assert_eq!(
        rt.branch_status(&fx.path(&["alpha"])),
        Some(BranchStatus::Ready)
    );

    // Now expand `alpha/nested` (depth 2) and `denied` (fails with PermissionDenied).
    let ExpandOutcome::Expanded { queued: false, .. } =
        rt.expand_for_pane(&root_pane, &fx.path(&["alpha", "nested"]), at_ms(40))
    else {
        panic!("expected nested expand");
    };
    let ExpandOutcome::Expanded { queued: false, .. } =
        rt.expand_for_pane(&root_pane, &fx.path(&["denied"]), at_ms(40))
    else {
        panic!("expected denied expand");
    };

    env.borrow()
        .latest_read_for(&fx.path(&["alpha", "nested"]))
        .unwrap()
        .complete_ok(nested_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["denied"]))
        .unwrap()
        .complete_err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "access denied",
        ));

    let upd = rt.poll_for_pane(Some(&root_pane), at_ms(50));
    assert!(upd.changed);

    // Typed failure inspection on `denied`.
    match rt.branch_status(&fx.path(&["denied"])) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(
                fail.kind,
                BranchFailureKind::Listing(ListingErrorKind::PermissionDenied)
            );
            assert!(fail.summary.contains("permission"));
        }
        other => panic!("expected PermissionDenied failure, got {other:?}"),
    }

    let proj_ready = rt.projection_for_pane(&root_pane).expect("ready proj");
    let rows = row_names(&proj_ready);
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[0], (0, "alpha [expanded]".to_owned()));
    assert_eq!(rows[1], (1, "nested [expanded]".to_owned()));
    assert_eq!(rows[2], (2, "deep.txt".to_owned()));
    assert_eq!(rows[3], (1, "a_file.txt".to_owned()));
    assert_eq!(rows[4], (0, "denied [expanded]".to_owned()));
    assert!(rows[5].0 == 1 && rows[5].1.starts_with("<failed:"));
    assert_eq!(rows[6], (0, "readme.md".to_owned()));

    // Verify Projection::remap_anchor when collapsing `alpha` falls back cleanly to `alpha`.
    let deep_row = proj_ready
        .row_of(&fx.path(&["alpha", "nested", "deep.txt"]))
        .expect("deep.txt row");
    assert_eq!(deep_row, 2);
    drop(proj_ready);

    // Descending sort change propagates from root to branches and preserves ordering.
    let desc_view = CompactView {
        sort: Sort {
            column: Column::Name,
            descending: true,
        },
        show_hidden: false,
        filter: String::new(),
    };
    let root_desc = fx.snapshot(&[], desc_view.clone());
    let root_desc_snap = ready_root(
        fx.root_folder(),
        root_pane.generation(),
        &root_desc,
        desc_view,
    );
    let _ = rt.sync_root(Some(&root_desc_snap), at_ms(60));
    // Wait briefly for toolkit ViewJob on `alpha` and `alpha/nested` to complete.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let _ = rt.poll(Some(&root_desc_snap), at_ms(70));
        let proj = rt.projection(&root_desc_snap).expect("desc proj");
        // In descending Name order (folders still first): denied before alpha.
        if let Some(Row::Entry { entry, .. }) = proj.row(0)
            && entry.name == "denied"
        {
            assert_eq!(proj.path_at(0), Some(fx.path(&["denied"])));
            // `alpha` is at index 2 (after denied + denied's failed row).
            assert_eq!(proj.path_at(2), Some(fx.path(&["alpha"])));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ViewJob sort propagation timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---------------------------------------------------------------------------
// 2. Stale completion regressions (collapse, re-expand, navigation, binding)
// ---------------------------------------------------------------------------

#[test]
fn stale_completion_after_collapse_and_reexpand_never_applies_to_replacement_branch() {
    let fx = PreparedTreeFixture::new("stale-reexpand");
    fx.create_dir(&["docs"]);
    fx.create_file(&["docs", "old.txt"], b"old");

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let old_docs_snap = fx.snapshot(&["docs"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view.clone(),
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    // Expand `docs` -> instance 1 starts read 1.
    let ExpandOutcome::Expanded {
        branch_id: first_id,
        queued: false,
    } = rt.expand(&root, &fx.path(&["docs"]), at_ms(10))
    else {
        panic!("expected expand 1");
    };
    let read1 = env
        .borrow()
        .latest_read_for(&fx.path(&["docs"]))
        .expect("read 1");

    // Collapse `docs` before read 1 completes -> read 1 MUST be cancelled.
    let upd = rt.collapse(&fx.path(&["docs"]), at_ms(20));
    assert_eq!(upd.pruned_branches, 1);
    assert!(read1.is_cancelled(), "collapse must cancel in-flight read");
    assert_eq!(rt.branch_count(), 0);

    // Late completion arrives on read 1 after collapse.
    read1.complete_ok(old_docs_snap.clone());
    let stale_wake1 = env.borrow().pop_wake().expect("stale wake 1");
    assert_eq!(stale_wake1.branch_id, first_id);
    let upd = rt.poll_wake(stale_wake1, Some(&root), at_ms(25));
    assert!(!upd.changed);
    assert_eq!(rt.branch_count(), 0);
    assert_eq!(rt.stats().dropped_stale_wakes, 1);

    // Re-expand `docs` -> allocates a fresh BranchId and read 2.
    let ExpandOutcome::Expanded {
        branch_id: second_id,
        queued: false,
    } = rt.expand(&root, &fx.path(&["docs"]), at_ms(30))
    else {
        panic!("expected expand 2");
    };
    assert_ne!(first_id, second_id);

    // Replaying stale wake from instance 1 must NOT touch instance 2!
    let upd = rt.poll_wake(stale_wake1, Some(&root), at_ms(35));
    assert!(!upd.changed);
    assert_eq!(rt.stats().dropped_stale_wakes, 2);
    assert!(matches!(
        rt.branch_status(&fx.path(&["docs"])),
        Some(BranchStatus::Loading { .. })
    ));

    // Prepare updated disk state for read 2 and verify only read 2 completes instance 2.
    fx.remove_file(&["docs", "old.txt"]);
    fx.create_file(&["docs", "new.txt"], b"new");
    let new_docs_snap = fx.snapshot(&["docs"], view);
    let read2 = env
        .borrow()
        .latest_read_for(&fx.path(&["docs"]))
        .expect("read 2");
    assert_ne!(read1.id, read2.id);

    // Even if a buggy reader injected read1's ReaderId into read2's stream, PaneListing drops it.
    read2.push_stale_complete(read1.id, old_docs_snap);
    let wake2_stale = env.borrow().pop_wake().expect("wake 2 stale");
    let _ = rt.poll_wake(wake2_stale, Some(&root), at_ms(40));
    assert!(matches!(
        rt.branch_status(&fx.path(&["docs"])),
        Some(BranchStatus::Loading { .. })
    ));

    // Now deliver genuine read 2 completion.
    read2.complete_ok(new_docs_snap);
    let wake2 = env.borrow().pop_wake().expect("wake 2");
    assert_eq!(wake2.branch_id, second_id);
    let upd = rt.poll_wake(wake2, Some(&root), at_ms(45));
    assert!(upd.changed);
    assert_eq!(
        rt.branch_status(&fx.path(&["docs"])),
        Some(BranchStatus::Ready)
    );

    let proj = rt.projection(&root).expect("proj");
    assert_eq!(
        row_names(&proj),
        vec![(0, "docs [expanded]".to_owned()), (1, "new.txt".to_owned())]
    );
}

#[test]
fn stale_completion_after_navigation_never_applies_to_new_root() {
    let fx_a = PreparedTreeFixture::new("nav-a");
    fx_a.create_dir(&["shared"]);
    fx_a.create_file(&["shared", "from_a.txt"], b"a");

    let fx_b = PreparedTreeFixture::new("nav-b");
    fx_b.create_dir(&["shared"]);
    fx_b.create_file(&["shared", "from_b.txt"], b"b");

    let view = CompactView::default();
    let root_a_snap = fx_a.snapshot(&[], view.clone());
    let shared_a_snap = fx_a.snapshot(&["shared"], view.clone());
    let root_b_snap = fx_b.snapshot(&[], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());

    let root_a = ready_root(
        fx_a.root_folder(),
        Generation::from_raw_for_test(1),
        &root_a_snap,
        view.clone(),
    );
    let _ = rt.sync_root(Some(&root_a), at_ms(0));
    let scope_a = rt.scope_id().expect("scope a");

    let ExpandOutcome::Expanded { .. } = rt.expand(&root_a, &fx_a.path(&["shared"]), at_ms(10))
    else {
        panic!("expand shared in A");
    };
    let read_a = env
        .borrow()
        .latest_read_for(&fx_a.path(&["shared"]))
        .expect("read A");

    // Navigate to root B (new folder + new generation).
    let root_b = ready_root(
        fx_b.root_folder(),
        Generation::from_raw_for_test(2),
        &root_b_snap,
        view,
    );
    let upd = rt.sync_root(Some(&root_b), at_ms(20));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 1);
    assert!(read_a.is_cancelled());
    assert_eq!(rt.branch_count(), 0);
    assert_ne!(rt.scope_id(), Some(scope_a));

    // Old completion arrives for A's branch.
    read_a.complete_ok(shared_a_snap);
    let stale_wake = env.borrow().pop_wake().expect("stale wake from A");
    assert_eq!(stale_wake.scope_id, scope_a);

    let upd = rt.poll_wake(stale_wake, Some(&root_b), at_ms(25));
    assert!(!upd.changed);
    assert_eq!(rt.branch_count(), 0);
    assert_eq!(rt.stats().dropped_stale_wakes, 1);

    // Projection against root A must now return None (replaced root!).
    assert!(rt.projection(&root_a).is_none());
    let proj_b = rt.projection(&root_b).expect("proj B");
    assert_eq!(row_names(&proj_b), vec![(0, "shared".to_owned())]);
}

#[test]
fn mispaired_directory_snapshot_is_rejected_and_never_mounted_in_projection() {
    let fx = PreparedTreeFixture::new("mispaired");
    fx.create_dir(&["docs"]);
    fx.create_dir(&["other"]);
    fx.create_file(&["other", "secret.txt"], b"wrong");

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let wrong_snap = fx.snapshot(&["other"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    let ExpandOutcome::Expanded { .. } = rt.expand(&root, &fx.path(&["docs"]), at_ms(10)) else {
        panic!("expand docs");
    };
    env.borrow()
        .latest_read_for(&fx.path(&["docs"]))
        .unwrap()
        .complete_ok(wrong_snap);

    let upd = rt.poll(Some(&root), at_ms(20));
    assert!(upd.changed);
    assert_eq!(rt.stats().binding_mismatches, 1);

    match rt.branch_status(&fx.path(&["docs"])) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(fail.kind, BranchFailureKind::BindingMismatch);
        }
        other => panic!("expected BindingMismatch failure, got {other:?}"),
    }

    let proj = rt.projection(&root).expect("proj");
    assert_eq!(proj.row_of(&fx.path(&["docs", "secret.txt"])), None);
    assert!(matches!(
        proj.row(1),
        Some(Row::Status {
            status: Status::Failed(_),
            ..
        })
    ));
}

// ---------------------------------------------------------------------------
// 3. Subtree collapse & prefix-aliasing safety (`a` vs `ab`)
// ---------------------------------------------------------------------------

#[test]
fn collapsing_parent_cancels_and_drops_all_descendants_without_touching_prefix_siblings() {
    let fx = PreparedTreeFixture::new("subtree-collapse");
    fx.create_dir(&["a", "b", "c"]);
    fx.create_dir(&["ab"]);
    fx.create_file(&["ab", "keep.txt"], b"keep");

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let a_snap = fx.snapshot(&["a"], view.clone());
    let b_snap = fx.snapshot(&["a", "b"], view.clone());
    let ab_snap = fx.snapshot(&["ab"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(
        factory,
        TreeLimits {
            max_expanded_branches: 16,
            max_depth: 8,
            max_concurrent_loads: 2,
        },
    );
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    // Expand `a` and `ab`, finish both so both are Ready with pending watches.
    let _ = rt.expand(&root, &fx.path(&["a"]), at_ms(10));
    let _ = rt.expand(&root, &fx.path(&["ab"]), at_ms(10));
    env.borrow()
        .latest_read_for(&fx.path(&["a"]))
        .unwrap()
        .complete_ok(a_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["ab"]))
        .unwrap()
        .complete_ok(ab_snap);
    let _ = rt.poll(Some(&root), at_ms(20));

    let a_pending_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["a"]))
        .expect("watch for a");
    let ab_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["ab"]))
        .expect("watch for ab")
        .finish_ready();
    let _ = rt.poll(Some(&root), at_ms(25));

    // Expand `a/b` -> Ready, then expand `a/b/c` -> stays Loading.
    let _ = rt.expand(&root, &fx.path(&["a", "b"]), at_ms(30));
    env.borrow()
        .latest_read_for(&fx.path(&["a", "b"]))
        .unwrap()
        .complete_ok(b_snap);
    let _ = rt.poll(Some(&root), at_ms(35));
    let b_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["a", "b"]))
        .expect("watch for a/b")
        .finish_ready();
    let _ = rt.poll(Some(&root), at_ms(40));

    let _ = rt.expand(&root, &fx.path(&["a", "b", "c"]), at_ms(45));
    let c_read = env
        .borrow()
        .latest_read_for(&fx.path(&["a", "b", "c"]))
        .expect("read for a/b/c");
    assert_eq!(rt.branch_count(), 4);

    // Collapse `a`: must drop `a`, `a/b`, and `a/b/c`, cancelling pending watch & read,
    // while leaving `ab` and its watch completely untouched!
    let upd = rt.collapse(&fx.path(&["a"]), at_ms(50));
    assert_eq!(upd.pruned_branches, 3);
    assert!(a_pending_watch.is_cancelled());
    assert!(b_watch.is_dropped());
    assert!(c_read.is_cancelled());

    assert_eq!(rt.branch_count(), 1);
    assert_eq!(
        rt.branch_status(&fx.path(&["ab"])),
        Some(BranchStatus::Ready)
    );
    assert!(!ab_watch.is_dropped());
    assert_eq!(rt.branch_status(&fx.path(&["a"])), None);
    assert_eq!(rt.branch_status(&fx.path(&["a", "b"])), None);
    assert_eq!(rt.branch_status(&fx.path(&["a", "b", "c"])), None);
}

// ---------------------------------------------------------------------------
// 4. Same-generation watch refresh & branch directory replacement
// ---------------------------------------------------------------------------

#[test]
fn same_generation_root_refresh_keeps_surviving_branches_and_prunes_removed_or_replaced() {
    let fx = PreparedTreeFixture::new("same-gen-root");
    fx.create_dir(&["keep"]);
    fx.create_file(&["keep", "stay.txt"], b"stay");
    fx.create_dir(&["removed", "child"]);
    fx.create_dir(&["replaced", "child"]);

    let view = CompactView::default();
    let root_snap_1 = fx.snapshot(&[], view.clone());
    let keep_snap = fx.snapshot(&["keep"], view.clone());
    let removed_snap = fx.snapshot(&["removed"], view.clone());
    let replaced_snap = fx.snapshot(&["replaced"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let gen1 = Generation::from_raw_for_test(1);
    let root1 = ready_root(fx.root_folder(), gen1, &root_snap_1, view.clone());
    let _ = rt.sync_root(Some(&root1), at_ms(0));

    // Expand `keep`, `removed`, `replaced` -> Ready, plus children under `removed` and `replaced`.
    let ExpandOutcome::Expanded {
        branch_id: keep_id, ..
    } = rt.expand(&root1, &fx.path(&["keep"]), at_ms(10))
    else {
        panic!("expand keep");
    };
    let _ = rt.expand(&root1, &fx.path(&["removed"]), at_ms(10));
    let _ = rt.expand(&root1, &fx.path(&["replaced"]), at_ms(10));

    env.borrow()
        .latest_read_for(&fx.path(&["keep"]))
        .unwrap()
        .complete_ok(keep_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["removed"]))
        .unwrap()
        .complete_ok(removed_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["replaced"]))
        .unwrap()
        .complete_ok(replaced_snap);
    let _ = rt.poll(Some(&root1), at_ms(20));

    let _ = rt.expand(&root1, &fx.path(&["removed", "child"]), at_ms(25));
    let _ = rt.expand(&root1, &fx.path(&["replaced", "child"]), at_ms(25));
    let removed_child_read = env
        .borrow()
        .latest_read_for(&fx.path(&["removed", "child"]))
        .unwrap();
    let replaced_child_read = env
        .borrow()
        .latest_read_for(&fx.path(&["replaced", "child"]))
        .unwrap();
    assert_eq!(rt.branch_count(), 5);

    // Mutate disk: remove `removed`, replace `replaced` directory with a regular FILE!
    fx.remove_dir_all(&["removed"]);
    fx.remove_dir_all(&["replaced"]);
    fx.create_file(&["replaced"], b"now a file");

    // Same-generation root watch refresh (still `gen1`!).
    let root_snap_2 = fx.snapshot(&[], view.clone());
    let root2 = ready_root(fx.root_folder(), gen1, &root_snap_2, view);
    let upd = rt.sync_root(Some(&root2), at_ms(40));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 4);
    assert!(removed_child_read.is_cancelled());
    assert!(replaced_child_read.is_cancelled());

    // `keep` survived with the exact same BranchId and ZERO extra reads!
    assert_eq!(rt.branch_count(), 1);
    assert_eq!(rt.branch_id(&fx.path(&["keep"])), Some(keep_id));
    assert_eq!(env.borrow().reads_for(&fx.path(&["keep"])).len(), 1);

    let proj = rt.projection(&root2).expect("refreshed proj");
    assert_eq!(
        row_names(&proj),
        vec![
            (0, "keep [expanded]".to_owned()),
            (1, "stay.txt".to_owned()),
            (0, "replaced".to_owned()),
        ]
    );
}

#[test]
fn branch_same_generation_watch_refresh_and_directory_replacement_drop_descendants() {
    let fx = PreparedTreeFixture::new("branch-watch-replace");
    fx.create_dir(&["parent", "stay"]);
    fx.create_dir(&["parent", "vanish", "leaf"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let parent_snap_1 = fx.snapshot(&["parent"], view.clone());
    let stay_snap = fx.snapshot(&["parent", "stay"], view.clone());
    let vanish_snap = fx.snapshot(&["parent", "vanish"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view.clone(),
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    // Expand `parent` -> Ready + Active watch.
    let _ = rt.expand(&root, &fx.path(&["parent"]), at_ms(10));
    env.borrow()
        .latest_read_for(&fx.path(&["parent"]))
        .unwrap()
        .complete_ok(parent_snap_1);
    let _ = rt.poll(Some(&root), at_ms(20));
    let parent_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["parent"]))
        .unwrap()
        .finish_ready();
    let _ = rt.poll(Some(&root), at_ms(25));
    assert_eq!(
        rt.branch_watch_status(&fx.path(&["parent"])),
        Some(&WatchStatus::Active)
    );

    // Expand `parent/stay`, `parent/vanish`, and `parent/vanish/leaf`.
    let _ = rt.expand(&root, &fx.path(&["parent", "stay"]), at_ms(30));
    let _ = rt.expand(&root, &fx.path(&["parent", "vanish"]), at_ms(30));
    env.borrow()
        .latest_read_for(&fx.path(&["parent", "stay"]))
        .unwrap()
        .complete_ok(stay_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["parent", "vanish"]))
        .unwrap()
        .complete_ok(vanish_snap);
    let _ = rt.poll(Some(&root), at_ms(35));
    let _ = rt.expand(&root, &fx.path(&["parent", "vanish", "leaf"]), at_ms(40));
    let leaf_read = env
        .borrow()
        .latest_read_for(&fx.path(&["parent", "vanish", "leaf"]))
        .unwrap();
    assert_eq!(rt.branch_count(), 4);

    // 1) Same-generation watch refresh on `parent`: `vanish` disappears, `stay` survives.
    fx.remove_dir_all(&["parent", "vanish"]);
    let parent_snap_2 = fx.snapshot(&["parent"], view);
    parent_watch.emit(Signal::Changed(Change::Removed(
        fx.path(&["parent", "vanish"]),
    )));
    let _ = rt.poll(Some(&root), at_ms(50));
    // Background refresh read started on `parent` while staying Ready.
    assert_eq!(
        rt.branch_status(&fx.path(&["parent"])),
        Some(BranchStatus::Ready)
    );
    env.borrow()
        .latest_read_for(&fx.path(&["parent"]))
        .unwrap()
        .complete_ok(parent_snap_2);
    let upd = rt.poll(Some(&root), at_ms(60));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 2); // `vanish` + `vanish/leaf`
    assert!(leaf_read.is_cancelled());
    assert_eq!(
        rt.branch_status(&fx.path(&["parent", "stay"])),
        Some(BranchStatus::Ready)
    );

    // 2) Now `parent` itself loses its local watch (e.g. directory replaced/deleted on disk).
    parent_watch.emit(Signal::Lost);
    let upd = rt.poll(Some(&root), at_ms(70));
    assert!(upd.changed);
    // `parent` left Ready (bumped generation -> Loading), so `parent/stay` MUST be dropped!
    assert_eq!(upd.pruned_branches, 1);
    assert_eq!(rt.branch_status(&fx.path(&["parent", "stay"])), None);
    assert!(matches!(
        rt.branch_status(&fx.path(&["parent"])),
        Some(BranchStatus::Loading { .. })
    ));

    // And if the rescan fails with NotFound (directory was deleted), `parent` shows Failed.
    env.borrow()
        .latest_read_for(&fx.path(&["parent"]))
        .unwrap()
        .complete_err(io::Error::new(io::ErrorKind::NotFound, "removed"));
    let _ = rt.poll(Some(&root), at_ms(80));
    match rt.branch_status(&fx.path(&["parent"])) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(
                fail.kind,
                BranchFailureKind::Listing(ListingErrorKind::NotFound)
            );
        }
        other => panic!("expected NotFound failure, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 5. Retired root & drive replacement regressions
// ---------------------------------------------------------------------------

#[test]
fn drive_retirement_and_replacement_cancel_all_branches_and_reject_stale_completions() {
    let view = CompactView::default();
    let root_folder = FolderPath::new(PathRoot::Drive('Z'), vec!["work".into()]);
    let root_path = root_folder.to_path_buf();
    let child_path = root_folder.join_segment("sub").to_path_buf();
    let root_src = SyntheticSource::new(root_path.clone(), vec![SyntheticEntry::folder("sub")]);

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        &root_folder,
        Generation::from_raw_for_test(1),
        &root_src,
        view.clone(),
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    let ExpandOutcome::Expanded { .. } = rt.expand(&root, &child_path, at_ms(10)) else {
        panic!("expand Z:\\work\\sub");
    };
    let old_read = env.borrow().latest_read_for(&child_path).expect("old read");

    // Drive Z: disconnected / retired.
    let disconnect = DriveUpdate::disconnected('Z').expect("drive update");
    let upd = rt.drives_changed(&disconnect, at_ms(20));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 1);
    assert!(old_read.is_cancelled());
    assert!(!rt.is_active());
    assert_eq!(rt.branch_count(), 0);
    assert!(rt.projection(&root).is_none());

    // Even if a caller passes the stale pre-retirement RootSnapshot before
    // root_pane processes drives_changed, TreeRuntime refuses to re-bind the
    // retired (folder, generation) incarnation.
    let stale_sync = rt.sync_root(Some(&root), at_ms(22));
    assert!(!stale_sync.changed);
    assert!(!rt.is_active());
    assert_eq!(
        rt.expand(&root, &child_path, at_ms(23)),
        ExpandOutcome::Rejected(ExpandReject::NoActiveRoot)
    );

    // A stale completion from the retired drive must be ignored.
    old_read.complete_err(io::Error::new(io::ErrorKind::NotFound, "late"));
    let stale_wake = env.borrow().pop_wake().expect("stale wake");
    let upd = rt.poll_wake(stale_wake, Some(&root), at_ms(25));
    assert!(!upd.changed);
    assert!(!rt.is_active());
    assert_eq!(rt.stats().dropped_stale_wakes, 1);

    // Even when a replacement drive arrives on the same letter Z: with a new root generation,
    // old wakes from the previous incarnation cannot apply.
    let replacement_root = ready_root(
        &root_folder,
        Generation::from_raw_for_test(2),
        &root_src,
        view,
    );
    let _ = rt.sync_root(Some(&replacement_root), at_ms(30));
    assert_eq!(rt.branch_count(), 0);
    let upd = rt.poll_wake(stale_wake, Some(&replacement_root), at_ms(35));
    assert!(!upd.changed);
    assert_eq!(rt.stats().dropped_stale_wakes, 2);
}

// ---------------------------------------------------------------------------
// 6. Ineligible expansion boundary regressions (fail closed, zero reads)
// ---------------------------------------------------------------------------

#[test]
fn ineligible_entries_fail_closed_with_zero_reads_started() {
    let view = CompactView::default();
    let root_folder = FolderPath::new(PathRoot::Drive('C'), vec!["root".into()]);
    let root_path = root_folder.to_path_buf();

    #[cfg(windows)]
    let lossy_name = {
        use std::os::windows::ffi::OsStringExt;
        // "bad" + unpaired UTF-16 high surrogate 0xD800
        std::ffi::OsString::from_wide(&[b'b' as u16, b'a' as u16, b'd' as u16, 0xD800])
    };
    #[cfg(unix)]
    let lossy_name = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![b'b', b'a', b'd', 0xFF])
    };

    let mut entries = vec![
        SyntheticEntry::file("plain.txt"),
        SyntheticEntry::folder("offline_dir").offline(),
        SyntheticEntry::folder("cloud_dir").placeholder(),
        SyntheticEntry::folder("junction_dir").reparse(ReparseKind::DirectoryLink),
        SyntheticEntry::folder("symlink_dir").reparse(ReparseKind::Link),
        SyntheticEntry::folder("other_reparse").reparse(ReparseKind::Other),
        SyntheticEntry::folder("trailing_dot."),
        SyntheticEntry::folder("trailing_space "),
        SyntheticEntry::folder("CON"),
        SyntheticEntry::folder("aux.txt"),
        SyntheticEntry::folder("COM1"),
        SyntheticEntry::folder("ads:stream"),
        SyntheticEntry::folder(lossy_name.clone()),
        SyntheticEntry::folder("valid_dir"),
    ];
    // Also test a link reported with Kind::Other + ReparseKind::DirectoryLink (as mdshared-app does).
    entries.push(SyntheticEntry {
        name: "kind_other_junction".into(),
        kind: Kind::Other,
        attributes: mdshared_app::dirlist::Attributes {
            hidden: false,
            system: false,
            read_only: false,
            offline: false,
            placeholder: false,
            reparse: ReparseKind::DirectoryLink,
        },
    });

    let root_src = SyntheticSource::new(root_path.clone(), entries);
    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        &root_folder,
        Generation::from_raw_for_test(1),
        &root_src,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    let cases: Vec<(PathBuf, ExpandReject)> = vec![
        (
            root_path.join("plain.txt"),
            ExpandReject::Ineligible(IneligibleReason::NotAFolder),
        ),
        (
            root_path.join("offline_dir"),
            ExpandReject::Ineligible(IneligibleReason::Offline),
        ),
        (
            root_path.join("cloud_dir"),
            ExpandReject::Ineligible(IneligibleReason::Placeholder),
        ),
        (
            root_path.join("junction_dir"),
            ExpandReject::Ineligible(IneligibleReason::ReparsePoint(ReparseKind::DirectoryLink)),
        ),
        (
            root_path.join("symlink_dir"),
            ExpandReject::Ineligible(IneligibleReason::ReparsePoint(ReparseKind::Link)),
        ),
        (
            root_path.join("other_reparse"),
            ExpandReject::Ineligible(IneligibleReason::ReparsePoint(ReparseKind::Other)),
        ),
        (
            root_path.join("kind_other_junction"),
            ExpandReject::Ineligible(IneligibleReason::ReparsePoint(ReparseKind::DirectoryLink)),
        ),
        (
            root_path.join("trailing_dot."),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
        (
            root_path.join("trailing_space "),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
        (
            root_path.join("CON"),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
        (
            root_path.join("aux.txt"),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
        (
            root_path.join("COM1"),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
        (
            root_path.join("ads:stream"),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
        (
            root_path.join(&lossy_name),
            ExpandReject::Ineligible(IneligibleReason::LossyNativeName),
        ),
        // Non-existent / lazy-tab unmounted path must never arm reads.
        (
            root_path.join("ghost_dir"),
            ExpandReject::NotVisibleInParent,
        ),
        (
            root_path.join("valid_dir").join("deep_lazy"),
            ExpandReject::ParentNotVisible,
        ),
        (
            root_path.join(".."),
            ExpandReject::Ineligible(IneligibleReason::UnsafeComponent),
        ),
    ];

    for (path, expected_reject) in cases {
        assert_eq!(
            rt.expand(&root, &path, at_ms(10)),
            ExpandOutcome::Rejected(expected_reject),
            "unexpected outcome for {path:?}"
        );
    }

    // Zero reads and zero branches must have been created!
    assert_eq!(rt.branch_count(), 0);
    assert_eq!(env.borrow().reads.len(), 0);
    assert_eq!(env.borrow().pending_watches.len(), 0);

    // Sanity check: the one valid normal folder succeeds.
    assert!(matches!(
        rt.expand(&root, &root_path.join("valid_dir"), at_ms(15)),
        ExpandOutcome::Expanded { queued: false, .. }
    ));
    assert_eq!(env.borrow().reads.len(), 1);
}

#[test]
fn root_refresh_turning_expanded_folder_into_reparse_or_offline_prunes_branch() {
    let view = CompactView::default();
    let drive = if cfg!(windows) {
        PathRoot::Drive('C')
    } else {
        PathRoot::Posix
    };
    let root_folder = FolderPath::new(drive, vec!["root".into()]);
    let root_path = root_folder.to_path_buf();
    let gen1 = Generation::from_raw_for_test(1);

    let src1 = SyntheticSource::new(
        root_path.clone(),
        vec![SyntheticEntry::folder("a"), SyntheticEntry::folder("b")],
    );
    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root1 = ready_root(&root_folder, gen1, &src1, view.clone());
    let _ = rt.sync_root(Some(&root1), at_ms(0));

    let _ = rt.expand(&root1, &root_path.join("a"), at_ms(10));
    let _ = rt.expand(&root1, &root_path.join("b"), at_ms(10));
    let read_a = env.borrow().latest_read_for(&root_path.join("a")).unwrap();
    let read_b = env.borrow().latest_read_for(&root_path.join("b")).unwrap();

    // Same-generation root refresh: `a` became a junction, `b` became offline!
    let src2 = SyntheticSource::new(
        root_path.clone(),
        vec![
            SyntheticEntry::folder("a").reparse(ReparseKind::DirectoryLink),
            SyntheticEntry::folder("b").offline(),
        ],
    );
    let root2 = ready_root(&root_folder, gen1, &src2, view);
    let upd = rt.sync_root(Some(&root2), at_ms(20));
    assert_eq!(upd.pruned_branches, 2);
    assert!(read_a.is_cancelled());
    assert!(read_b.is_cancelled());
    assert_eq!(rt.branch_count(), 0);
}

// ---------------------------------------------------------------------------
// 7. Bounded work regressions (max_branches, max_depth, max_concurrent_loads,
//    remote quarantine & disconnected policies)
// ---------------------------------------------------------------------------

#[test]
fn bounded_expansion_enforces_max_branches_max_depth_and_concurrent_load_queue() {
    let fx = PreparedTreeFixture::new("bounded");
    fx.create_dir(&["d1", "nested", "too_deep"]);
    fx.create_dir(&["d2"]);
    fx.create_dir(&["d3"]);
    fx.create_dir(&["d4"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let d1_snap = fx.snapshot(&["d1"], view.clone());
    let nested_snap = fx.snapshot(&["d1", "nested"], view.clone());
    let d2_snap = fx.snapshot(&["d2"], view.clone());
    let d3_snap = fx.snapshot(&["d3"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(
        factory,
        TreeLimits {
            max_expanded_branches: 3,
            max_depth: 2,
            max_concurrent_loads: 2,
        },
    );
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    // Expand d1, d2 (live), d3 (queued because max_concurrent_loads == 2).
    assert!(matches!(
        rt.expand(&root, &fx.path(&["d1"]), at_ms(10)),
        ExpandOutcome::Expanded { queued: false, .. }
    ));
    assert!(matches!(
        rt.expand(&root, &fx.path(&["d2"]), at_ms(10)),
        ExpandOutcome::Expanded { queued: false, .. }
    ));
    assert!(matches!(
        rt.expand(&root, &fx.path(&["d3"]), at_ms(10)),
        ExpandOutcome::Expanded { queued: true, .. }
    ));
    // 4th branch exceeds max_expanded_branches == 3 -> rejected with zero I/O!
    assert_eq!(
        rt.expand(&root, &fx.path(&["d4"]), at_ms(10)),
        ExpandOutcome::Rejected(ExpandReject::MaxBranchesReached)
    );
    assert_eq!(rt.active_initial_loads(), 2);
    assert_eq!(rt.queued_branch_count(), 1);
    assert_eq!(
        rt.branch_status(&fx.path(&["d3"])),
        Some(BranchStatus::Queued)
    );
    assert_eq!(env.borrow().reads_for(&fx.path(&["d3"])).len(), 0);

    // Queued branch still renders as Branch::Loading in Projection.
    let proj = rt.projection(&root).expect("proj with queued");
    assert!(matches!(
        proj.row(proj.row_of(&fx.path(&["d3"])).unwrap() + 1),
        Some(Row::Status {
            status: Status::Loading,
            ..
        })
    ));
    drop(proj);

    // Completing d1 frees a load slot -> d3 promotes automatically on poll!
    env.borrow()
        .latest_read_for(&fx.path(&["d1"]))
        .unwrap()
        .complete_ok(d1_snap);
    let upd = rt.poll(Some(&root), at_ms(20));
    assert_eq!(upd.started_branches, 1);
    assert_eq!(rt.queued_branch_count(), 0);
    assert_eq!(env.borrow().reads_for(&fx.path(&["d3"])).len(), 1);

    // Collapse d2 and d3 to free capacity for depth test: d1 (depth 1) -> nested (depth 2) -> too_deep (depth 3).
    env.borrow()
        .latest_read_for(&fx.path(&["d2"]))
        .unwrap()
        .complete_ok(d2_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["d3"]))
        .unwrap()
        .complete_ok(d3_snap);
    let _ = rt.poll(Some(&root), at_ms(30));
    let _ = rt.collapse(&fx.path(&["d2"]), at_ms(35));
    let _ = rt.collapse(&fx.path(&["d3"]), at_ms(35));

    assert!(matches!(
        rt.expand(&root, &fx.path(&["d1", "nested"]), at_ms(40)),
        ExpandOutcome::Expanded { queued: false, .. }
    ));
    env.borrow()
        .latest_read_for(&fx.path(&["d1", "nested"]))
        .unwrap()
        .complete_ok(nested_snap);
    let _ = rt.poll(Some(&root), at_ms(45));

    // Depth 3 exceeds max_depth == 2 -> rejected with zero reads!
    assert_eq!(
        rt.expand(&root, &fx.path(&["d1", "nested", "too_deep"]), at_ms(50)),
        ExpandOutcome::Rejected(ExpandReject::MaxDepthReached)
    );
    assert_eq!(
        env.borrow()
            .reads_for(&fx.path(&["d1", "nested", "too_deep"]))
            .len(),
        0
    );
}

#[test]
fn collapsing_queued_branch_drops_it_without_ever_starting_a_read() {
    let fx = PreparedTreeFixture::new("cancel-queued");
    fx.create_dir(&["d1"]);
    fx.create_dir(&["d2"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let d1_snap = fx.snapshot(&["d1"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(
        factory,
        TreeLimits {
            max_expanded_branches: 4,
            max_depth: 4,
            max_concurrent_loads: 1,
        },
    );
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    let _ = rt.expand(&root, &fx.path(&["d1"]), at_ms(10));
    assert!(matches!(
        rt.expand(&root, &fx.path(&["d2"]), at_ms(10)),
        ExpandOutcome::Expanded { queued: true, .. }
    ));

    // Collapse d2 while still queued.
    let upd = rt.collapse(&fx.path(&["d2"]), at_ms(15));
    assert_eq!(upd.pruned_branches, 1);

    // Finish d1 and poll: d2 must NEVER start a read.
    env.borrow()
        .latest_read_for(&fx.path(&["d1"]))
        .unwrap()
        .complete_ok(d1_snap);
    let upd = rt.poll(Some(&root), at_ms(20));
    assert_eq!(upd.started_branches, 0);
    assert_eq!(env.borrow().reads_for(&fx.path(&["d2"])).len(), 0);
}

#[test]
fn remote_quarantine_and_watch_loss_follow_pane_listing_policies() {
    let view = CompactView::default();
    // Backslash paths have no parent on other systems.
    let unc_root = if cfg!(windows) {
        FolderPath::new(PathRoot::unc("nas", "share"), vec![])
    } else {
        FolderPath::new(PathRoot::Posix, vec!["share".into()])
    };
    let unc_root_path = unc_root.to_path_buf();
    let branch_a = unc_root.join_segment("a").to_path_buf();
    let branch_b = unc_root.join_segment("b").to_path_buf();
    let root_src = SyntheticSource::new(
        unc_root_path.clone(),
        vec![SyntheticEntry::folder("a"), SyntheticEntry::folder("b")],
    );

    let (factory, env) = FakeBranchFactory::new();
    env.borrow_mut().remote_posix = true;
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(&unc_root, Generation::from_raw_for_test(1), &root_src, view);
    let _ = rt.sync_root(Some(&root), at_secs(0));

    // Expand `a` -> let it time out at 15 s via tick() -> quarantines `unc:nas` for 30 s!
    let _ = rt.expand(&root, &branch_a, at_secs(1));
    assert_eq!(env.borrow().reads_for(&branch_a).len(), 1);
    let _ = rt.tick(Some(&root), at_secs(17));
    match rt.branch_status(&branch_a) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(
                fail.kind,
                BranchFailureKind::Listing(ListingErrorKind::TimedOut)
            );
        }
        other => panic!("expected TimedOut, got {other:?}"),
    }

    // Expanding sibling `b` on the same quarantined server fails immediately with ZERO reads!
    let _ = rt.expand(&root, &branch_b, at_secs(20));
    assert_eq!(env.borrow().reads_for(&branch_b).len(), 0);
    match rt.branch_status(&branch_b) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(
                fail.kind,
                BranchFailureKind::Listing(ListingErrorKind::Unreachable)
            );
        }
        other => panic!("expected quarantined Unreachable, got {other:?}"),
    }

    // `b` was never tried, so it is read once the quarantine is over. `a` was
    // tried and waits for an explicit retry.
    let _ = rt.poll(Some(&root), at_secs(46));
    assert_eq!(env.borrow().reads_for(&branch_b).len(), 0);
    let _ = rt.poll(Some(&root), at_secs(50));
    assert_eq!(env.borrow().reads_for(&branch_b).len(), 1);
    assert_eq!(env.borrow().reads_for(&branch_a).len(), 1);
    assert!(matches!(
        rt.retry_branch(&root, &branch_a, at_secs(50)),
        RetryOutcome::Retried { queued: false, .. }
    ));
    assert_eq!(env.borrow().reads_for(&branch_a).len(), 2);
}

#[test]
fn remote_branch_watch_loss_disconnects_drops_descendants_and_recovers_on_explicit_signal() {
    let fx = PreparedTreeFixture::new("remote-disc");
    fx.create_dir(&["sub", "deep"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let sub_snap = fx.snapshot(&["sub"], view.clone());
    let deep_snap = fx.snapshot(&["sub", "deep"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    // Mark fixture drive letter as remote in FakeReachability so PaneListing applies remote watch policies!
    if let PathRoot::Drive(letter) = *fx.root_folder().root() {
        env.borrow_mut().remote_drives.insert(letter);
    }
    env.borrow_mut().remote_posix = true;

    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_secs(0));

    let _ = rt.expand(&root, &fx.path(&["sub"]), at_secs(1));
    env.borrow()
        .latest_read_for(&fx.path(&["sub"]))
        .unwrap()
        .complete_ok(sub_snap.clone());
    let _ = rt.poll(Some(&root), at_secs(2));
    let sub_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["sub"]))
        .unwrap()
        .finish_ready();
    let _ = rt.poll(Some(&root), at_secs(3));
    // Remote watch activation triggers one catch-up refresh in PaneListing; finish it.
    let catch_up = env.borrow().latest_read_for(&fx.path(&["sub"]));
    if let Some(catch_up) = catch_up
        && !catch_up.is_cancelled()
    {
        catch_up.complete_ok(sub_snap.clone());
        let _ = rt.poll(Some(&root), at_secs(4));
    }

    // Expand grandchild `sub/deep` -> Ready.
    let _ = rt.expand(&root, &fx.path(&["sub", "deep"]), at_secs(5));
    env.borrow()
        .latest_read_for(&fx.path(&["sub", "deep"]))
        .unwrap()
        .complete_ok(deep_snap);
    let _ = rt.poll(Some(&root), at_secs(6));
    assert_eq!(rt.branch_count(), 2);

    // Remote watcher loses connection -> `sub` becomes Disconnected, `sub/deep` is dropped!
    sub_watch.emit(Signal::Lost);
    let upd = rt.poll(Some(&root), at_secs(10));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 1);
    assert!(matches!(
        rt.branch_status(&fx.path(&["sub"])),
        Some(BranchStatus::Disconnected { .. })
    ));
    assert_eq!(rt.branch_status(&fx.path(&["sub", "deep"])), None);

    // In Projection, Disconnected branch surfaces as Branch::Failed("Connection lost.").
    let proj = rt.projection(&root).expect("proj with disconnected");
    assert_eq!(
        row_names(&proj),
        vec![
            (0, "sub [expanded]".to_owned()),
            (1, "<failed: Connection lost.>".to_owned()),
        ]
    );
    drop(proj);

    // Explicit focus/reconnect recovery starts a refresh and restores Ready on success.
    let reads_before = env.borrow().reads_for(&fx.path(&["sub"])).len();
    let _ = rt.recover_remote(&root, at_secs(11));
    assert_eq!(
        env.borrow().reads_for(&fx.path(&["sub"])).len(),
        reads_before + 1
    );
    env.borrow()
        .latest_read_for(&fx.path(&["sub"]))
        .unwrap()
        .complete_ok(sub_snap);
    let _ = rt.poll(Some(&root), at_secs(12));
    assert_eq!(
        rt.branch_status(&fx.path(&["sub"])),
        Some(BranchStatus::Ready)
    );
}

// ---------------------------------------------------------------------------
// 8. Leaving Tree, tab hiding, and shutdown
// ---------------------------------------------------------------------------

#[test]
fn leave_tree_hide_tab_and_shutdown_cancel_and_drop_everything() {
    let fx = PreparedTreeFixture::new("lifecycle-teardown");
    fx.create_dir(&["one"]);
    fx.create_dir(&["two"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let one_snap = fx.snapshot(&["one"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(
        factory,
        TreeLimits {
            max_expanded_branches: 8,
            max_depth: 4,
            max_concurrent_loads: 1,
        },
    );
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );

    // 1) leave_tree cancels live reads, drops watches, clears queued branches & root.
    let _ = rt.sync_root(Some(&root), at_ms(0));
    let _ = rt.expand(&root, &fx.path(&["one"]), at_ms(10));
    let _ = rt.expand(&root, &fx.path(&["two"]), at_ms(10));
    let read_one = env.borrow().latest_read_for(&fx.path(&["one"])).unwrap();
    let upd = rt.leave_tree(at_ms(20));
    assert_eq!(upd.pruned_branches, 2);
    assert!(read_one.is_cancelled());
    assert!(!rt.is_active());
    assert_eq!(rt.branch_count(), 0);
    assert_eq!(rt.next_deadline(), None);
    assert!(rt.projection(&root).is_none());

    // 2) Re-entering Tree later starts fresh (zero stale branches) and hide_tab tears down again.
    let _ = rt.sync_root(Some(&root), at_ms(30));
    let _ = rt.expand(&root, &fx.path(&["one"]), at_ms(35));
    env.borrow()
        .latest_read_for(&fx.path(&["one"]))
        .unwrap()
        .complete_ok(one_snap);
    let _ = rt.poll(Some(&root), at_ms(40));
    let watch_one = env
        .borrow()
        .latest_watch_for(&fx.path(&["one"]))
        .unwrap()
        .finish_ready();
    let _ = rt.poll(Some(&root), at_ms(45));
    assert!(!watch_one.is_dropped());

    let upd = rt.hide_tab(at_ms(50));
    assert_eq!(upd.pruned_branches, 1);
    assert!(watch_one.is_dropped());
    assert!(!rt.is_active());
    assert_eq!(rt.branch_count(), 0);

    // 3) Re-entering again, then shutdown permanently rejects all further work and wakes.
    let _ = rt.sync_root(Some(&root), at_ms(60));
    let _ = rt.expand(&root, &fx.path(&["one"]), at_ms(65));
    let read_before_shutdown = env.borrow().latest_read_for(&fx.path(&["one"])).unwrap();
    let upd = rt.shutdown(at_ms(70));
    assert_eq!(upd.pruned_branches, 1);
    assert!(read_before_shutdown.is_cancelled());
    assert!(rt.is_shutdown());
    assert!(!rt.is_active());

    let upd_after = rt.sync_root(Some(&root), at_ms(80));
    assert!(!upd_after.changed);
    assert_eq!(
        rt.expand(&root, &fx.path(&["one"]), at_ms(85)),
        ExpandOutcome::Rejected(ExpandReject::Shutdown)
    );
    assert_eq!(
        rt.retry_branch(&root, &fx.path(&["one"]), at_ms(85)),
        RetryOutcome::Rejected(ExpandReject::Shutdown)
    );
    let stale_wakes_before = rt.stats().dropped_stale_wakes;
    let _ = rt.poll_wake(read_before_shutdown.wake, Some(&root), at_ms(90));
    assert_eq!(rt.stats().dropped_stale_wakes, stale_wakes_before + 1);
}

// ---------------------------------------------------------------------------
// 9. Production RealBranchFactory + NetServices default adapter test
// ---------------------------------------------------------------------------

#[test]
fn real_branch_factory_uses_net_services_quarantine_and_reads_local_branch() {
    let fx = PreparedTreeFixture::new("real-factory");
    fx.create_dir(&["sub"]);
    fx.create_file(&["sub", "hello.txt"], b"world");

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());

    let net = NetServices::default();
    let now = Instant::now();
    // Pre-quarantine a UNC server in the shared NetServices reachability cache
    // to confirm RealTreeRuntime inherits process-wide quarantine with zero I/O.
    let unc_root = FolderPath::new(PathRoot::unc("dead-host", "share"), vec![]);
    net.reachability()
        .record_timeout_location(&Location::folder(unc_root.clone()), now);

    let wakes: Arc<Mutex<Vec<BranchWake>>> = Arc::new(Mutex::new(Vec::new()));
    let wakes_cb = Arc::clone(&wakes);
    let mut rt = RealTreeRuntime::new(net, TreeLimits::default(), move |w| {
        wakes_cb.lock().unwrap().push(w);
    });

    // 1) Quarantined UNC branch fails immediately without touching the network.
    let unc_src =
        SyntheticSource::new(unc_root.to_path_buf(), vec![SyntheticEntry::folder("docs")]);
    let unc_snap = ready_root(
        &unc_root,
        Generation::from_raw_for_test(1),
        &unc_src,
        view.clone(),
    );
    let _ = rt.sync_root(Some(&unc_snap), now);
    assert!(matches!(
        rt.expand(&unc_snap, &unc_root.join_segment("docs").to_path_buf(), now),
        ExpandOutcome::Expanded { queued: false, .. }
    ));
    match rt.branch_status(&unc_root.join_segment("docs").to_path_buf()) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(
                fail.kind,
                BranchFailureKind::Listing(ListingErrorKind::Unreachable)
            );
        }
        other => panic!("expected quarantined Unreachable on real factory, got {other:?}"),
    }

    // 2) Navigate to local fixture and expand `sub` through RealPaneListing.
    let local_root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(2),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&local_root), now);
    let ExpandOutcome::Expanded {
        branch_id: sub_id,
        queued: false,
    } = rt.expand(&local_root, &fx.path(&["sub"]), now)
    else {
        panic!("expected local expand");
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = rt.poll(Some(&local_root), Instant::now());
        if rt.branch_status(&fx.path(&["sub"])) == Some(BranchStatus::Ready) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "real local branch read timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let proj = rt.projection(&local_root).expect("real projection");
    assert_eq!(
        row_names(&proj),
        vec![
            (0, "sub [expanded]".to_owned()),
            (1, "hello.txt".to_owned()),
        ]
    );
    assert!(wakes.lock().unwrap().iter().any(|w| w.branch_id == sub_id));
    drop(proj);
    let _ = rt.shutdown(Instant::now());
}

#[test]
fn root_navigation_quiet_stage_immediately_drops_branches() {
    let fx = PreparedTreeFixture::new("nav-quiet");
    fx.create_dir(&["sub"]);
    fx.create_dir(&["other"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let sub_snap = fx.snapshot(&["sub"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let mut root_pane = root_pane_with_snapshot(&env, fx.root_folder(), root_snap, at_ms(0));

    let _ = rt.sync_root_pane(Some(&root_pane), at_ms(10));
    let _ = rt.expand_for_pane(&root_pane, &fx.path(&["sub"]), at_ms(15));
    env.borrow()
        .latest_read_for(&fx.path(&["sub"]))
        .unwrap()
        .complete_ok(sub_snap);
    let _ = rt.poll_for_pane(Some(&root_pane), at_ms(20));
    let sub_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["sub"]))
        .unwrap()
        .finish_ready();
    let _ = rt.poll_for_pane(Some(&root_pane), at_ms(25));
    assert_eq!(rt.branch_count(), 1);

    // Navigate root_pane to `other`: pane enters Loading { stage: Quiet } while
    // `root_pane.listing()` still holds the previous snapshot for 150 ms.
    let _ = root_pane.navigate(Location::folder(fx.folder(&["other"])), at_ms(30));
    assert!(matches!(
        root_pane.phase(),
        PanePhase::Loading {
            stage: LoadStage::Quiet,
            ..
        }
    ));
    assert!(root_pane.listing().is_some());

    // TreeRuntime MUST treat Quiet navigation as Unavailable and drop branches immediately!
    let upd = rt.sync_root_pane(Some(&root_pane), at_ms(35));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 1);
    assert!(sub_watch.is_dropped());
    assert!(!rt.is_active());
    assert!(rt.projection_for_pane(&root_pane).is_none());
}

#[test]
fn root_disconnected_blocks_new_expansions_but_preserves_ready_projection() {
    let fx = PreparedTreeFixture::new("root-disc");
    fx.create_dir(&["one"]);
    fx.create_file(&["one", "a.txt"], b"a");
    fx.create_dir(&["two"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let one_snap = fx.snapshot(&["one"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let gen1 = Generation::from_raw_for_test(1);
    let root_ready = ready_root(fx.root_folder(), gen1, &root_snap, view.clone());
    let _ = rt.sync_root(Some(&root_ready), at_ms(0));

    let _ = rt.expand(&root_ready, &fx.path(&["one"]), at_ms(10));
    env.borrow()
        .latest_read_for(&fx.path(&["one"]))
        .unwrap()
        .complete_ok(one_snap);
    let _ = rt.poll(Some(&root_ready), at_ms(20));

    // Root transitions to Disconnected with same generation.
    let root_disc = RootSnapshot {
        folder: fx.root_folder(),
        generation: gen1,
        phase: super::RootPhase::Disconnected,
        view,
        source: Some(&root_snap),
        share: false,
        share_read: None,
    };
    let upd = rt.sync_root(Some(&root_disc), at_ms(30));
    assert!(upd.changed);

    // New expansion is refused while disconnected (zero reads started).
    assert_eq!(
        rt.expand(&root_disc, &fx.path(&["two"]), at_ms(35)),
        ExpandOutcome::Rejected(ExpandReject::RootDisconnected)
    );
    assert_eq!(env.borrow().reads_for(&fx.path(&["two"])).len(), 0);

    // Existing ready branch still projects cleanly.
    let proj = rt.projection(&root_disc).expect("disconnected proj");
    assert_eq!(
        row_names(&proj),
        vec![
            (0, "one [expanded]".to_owned()),
            (1, "a.txt".to_owned()),
            (0, "two".to_owned()),
        ]
    );
}

#[test]
fn background_refresh_not_found_drops_descendants_and_surfaces_failed_branch() {
    let fx = PreparedTreeFixture::new("bg-fail");
    fx.create_dir(&["parent", "child"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let parent_snap = fx.snapshot(&["parent"], view.clone());
    let child_snap = fx.snapshot(&["parent", "child"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    let _ = rt.expand(&root, &fx.path(&["parent"]), at_ms(10));
    env.borrow()
        .latest_read_for(&fx.path(&["parent"]))
        .unwrap()
        .complete_ok(parent_snap);
    let _ = rt.poll(Some(&root), at_ms(20));
    let parent_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["parent"]))
        .unwrap()
        .finish_ready();
    let _ = rt.poll(Some(&root), at_ms(25));

    let _ = rt.expand(&root, &fx.path(&["parent", "child"]), at_ms(30));
    env.borrow()
        .latest_read_for(&fx.path(&["parent", "child"]))
        .unwrap()
        .complete_ok(child_snap);
    let _ = rt.poll(Some(&root), at_ms(35));
    let child_watch = env
        .borrow()
        .latest_watch_for(&fx.path(&["parent", "child"]))
        .unwrap()
        .finish_ready();
    let _ = rt.poll(Some(&root), at_ms(40));

    // Parent watcher triggers background refresh, which fails with NotFound (directory removed/replaced).
    parent_watch.emit(Signal::Rescan);
    let _ = rt.poll(Some(&root), at_ms(50));
    env.borrow()
        .latest_read_for(&fx.path(&["parent"]))
        .unwrap()
        .complete_err(io::Error::new(io::ErrorKind::NotFound, "directory gone"));

    let upd = rt.poll(Some(&root), at_ms(60));
    assert!(upd.changed);
    assert_eq!(upd.pruned_branches, 1);
    assert!(child_watch.is_dropped());
    assert_eq!(rt.branch_status(&fx.path(&["parent", "child"])), None);
    match rt.branch_status(&fx.path(&["parent"])) {
        Some(BranchStatus::Failed(fail)) => {
            assert_eq!(
                fail.kind,
                BranchFailureKind::Listing(ListingErrorKind::NotFound)
            );
        }
        other => panic!("expected NotFound failure, got {other:?}"),
    }
}

#[test]
fn filter_change_hiding_expanded_folder_cancels_and_drops_subtree() {
    let fx = PreparedTreeFixture::new("filter-prune");
    fx.create_dir(&["alpha", "sub"]);
    fx.create_dir(&["beta"]);

    let all_view = CompactView::default();
    let root_all = fx.snapshot(&[], all_view.clone());
    let alpha_all = fx.snapshot(&["alpha"], all_view.clone());
    let beta_all = fx.snapshot(&["beta"], all_view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let gen1 = Generation::from_raw_for_test(1);
    let root1 = ready_root(fx.root_folder(), gen1, &root_all, all_view);
    let _ = rt.sync_root(Some(&root1), at_ms(0));

    let _ = rt.expand(&root1, &fx.path(&["alpha"]), at_ms(10));
    let _ = rt.expand(&root1, &fx.path(&["beta"]), at_ms(10));
    env.borrow()
        .latest_read_for(&fx.path(&["alpha"]))
        .unwrap()
        .complete_ok(alpha_all);
    env.borrow()
        .latest_read_for(&fx.path(&["beta"]))
        .unwrap()
        .complete_ok(beta_all);
    let _ = rt.poll(Some(&root1), at_ms(20));

    let _ = rt.expand(&root1, &fx.path(&["alpha", "sub"]), at_ms(25));
    let sub_read = env
        .borrow()
        .latest_read_for(&fx.path(&["alpha", "sub"]))
        .unwrap();

    // Filter root to "beta" (same generation!): `alpha` and `alpha/sub` disappear and must be pruned.
    let filtered_view = CompactView {
        sort: Sort::DEFAULT,
        show_hidden: false,
        filter: "beta".to_owned(),
    };
    let root_filtered = fx.snapshot(&[], filtered_view.clone());
    let root2 = ready_root(fx.root_folder(), gen1, &root_filtered, filtered_view);
    let upd = rt.sync_root(Some(&root2), at_ms(30));
    assert_eq!(upd.pruned_branches, 2);
    assert!(sub_read.is_cancelled());
    assert_eq!(rt.branch_count(), 1);
    assert_eq!(
        rt.branch_status(&fx.path(&["beta"])),
        Some(BranchStatus::Ready)
    );
}

#[test]
fn per_server_watch_slot_busy_unblocks_sibling_when_wake_arrives() {
    let fx = PreparedTreeFixture::new("watch-slot");
    fx.create_dir(&["one"]);
    fx.create_dir(&["two"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let one_snap = fx.snapshot(&["one"], view.clone());
    let two_snap = fx.snapshot(&["two"], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    // Simulate per-server watch slot busy on `two`.
    env.borrow_mut()
        .server_busy_watch_paths
        .insert(fx.path(&["two"]));

    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_secs(0));

    let _ = rt.expand(&root, &fx.path(&["one"]), at_secs(1));
    let _ = rt.expand(&root, &fx.path(&["two"]), at_secs(1));
    env.borrow()
        .latest_read_for(&fx.path(&["one"]))
        .unwrap()
        .complete_ok(one_snap);
    env.borrow()
        .latest_read_for(&fx.path(&["two"]))
        .unwrap()
        .complete_ok(two_snap);
    let _ = rt.poll(Some(&root), at_secs(2));
    let _ = env.borrow().drain_wakes();

    assert_eq!(
        rt.branch_status(&fx.path(&["two"])),
        Some(BranchStatus::Ready)
    );
    assert!(matches!(
        rt.branch_watch_status(&fx.path(&["two"])),
        Some(WatchStatus::WaitingForSlot { .. })
    ));

    // Free the slot and finish `one`'s pending watch -> wake for `one` also lets `two` acquire its slot!
    env.borrow_mut()
        .server_busy_watch_paths
        .remove(&fx.path(&["two"]));
    let _watch_one = env
        .borrow()
        .latest_watch_for(&fx.path(&["one"]))
        .unwrap()
        .finish_ready();
    let wake_one = env.borrow().pop_wake().expect("wake for one");
    let _ = rt.poll_wake(wake_one, Some(&root), at_secs(3));

    assert_eq!(
        rt.branch_watch_status(&fx.path(&["one"])),
        Some(&WatchStatus::Active)
    );
    assert!(matches!(
        rt.branch_watch_status(&fx.path(&["two"])),
        Some(WatchStatus::Pending { .. })
    ));
}

#[test]
fn refresh_visible_respects_max_concurrent_loads_for_failed_branches() {
    let fx = PreparedTreeFixture::new("refresh-cap");
    fx.create_dir(&["f1"]);
    fx.create_dir(&["f2"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());

    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(
        factory,
        TreeLimits {
            max_expanded_branches: 4,
            max_depth: 4,
            max_concurrent_loads: 1,
        },
    );
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    // Fail f1, then f2 promotes and fails too.
    let _ = rt.expand(&root, &fx.path(&["f1"]), at_ms(10));
    let _ = rt.expand(&root, &fx.path(&["f2"]), at_ms(10));
    env.borrow()
        .latest_read_for(&fx.path(&["f1"]))
        .unwrap()
        .complete_err(io::Error::new(io::ErrorKind::PermissionDenied, "denied 1"));
    let _ = rt.poll(Some(&root), at_ms(20));
    env.borrow()
        .latest_read_for(&fx.path(&["f2"]))
        .unwrap()
        .complete_err(io::Error::new(io::ErrorKind::PermissionDenied, "denied 2"));
    let _ = rt.poll(Some(&root), at_ms(30));

    assert!(matches!(
        rt.branch_status(&fx.path(&["f1"])),
        Some(BranchStatus::Failed(_))
    ));
    assert!(matches!(
        rt.branch_status(&fx.path(&["f2"])),
        Some(BranchStatus::Failed(_))
    ));

    // F5 refresh_visible must start at most max_concurrent_loads (1) foreground reload.
    let _ = rt.refresh_visible(&root, at_ms(40));
    assert_eq!(rt.active_initial_loads(), 1);
}

#[test]
fn trailing_separator_expand_and_collapse_normalize_to_single_branch() {
    let fx = PreparedTreeFixture::new("trailing-sep");
    fx.create_dir(&["docs"]);

    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());

    let (factory, _env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let _ = rt.sync_root(Some(&root), at_ms(0));

    let docs = fx.path(&["docs"]);
    let mut trailing = docs.as_os_str().to_os_string();
    trailing.push(std::path::MAIN_SEPARATOR_STR);
    let docs_trailing = PathBuf::from(trailing);

    let ExpandOutcome::Expanded { branch_id, .. } = rt.expand(&root, &docs_trailing, at_ms(10))
    else {
        panic!("expected expand with trailing sep");
    };
    assert_eq!(
        rt.expand(&root, &docs, at_ms(15)),
        ExpandOutcome::AlreadyExpanded(branch_id)
    );
    assert_eq!(rt.branch_count(), 1);

    let upd = rt.collapse(&docs_trailing, at_ms(20));
    assert_eq!(upd.pruned_branches, 1);
    assert_eq!(rt.branch_count(), 0);
}

// Helper trait to construct synthetic Generations in tests cleanly without
// modifying mdfile-core (which only exposes `PaneListing::generation()`).
trait GenerationExt {
    fn from_raw_for_test(n: u64) -> Generation;
}

impl GenerationExt for Generation {
    fn from_raw_for_test(n: u64) -> Generation {
        let env = super::harness::SharedFakeEnv::new();
        let mut factory = FakeBranchFactory {
            env,
            created_wakes: Vec::new(),
        };
        let mut pane = super::BranchFactory::create_branch(
            &mut factory,
            BranchWake {
                scope_id: ScopeId(0),
                branch_id: super::BranchId(0),
            },
        );
        let folder = FolderPath::new(PathRoot::Drive('C'), vec![]);
        for _ in 0..n {
            let _ = pane.navigate(Location::folder(folder.clone()), at_ms(0));
        }
        pane.generation()
    }
}

#[test]
fn a_full_server_lane_queues_the_branch_instead_of_failing_it() {
    let fx = PreparedTreeFixture::new("busy");
    fx.create_dir(&["a"]);
    fx.create_dir(&["b"]);
    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view,
    );
    let (a, b) = (fx.path(&["a"]), fx.path(&["b"]));
    let refuse = || {
        let busy = std::io::ErrorKind::WouldBlock;
        env.borrow_mut().start_read_errors.insert(a.clone(), busy);
    };
    refuse();
    assert!(matches!(
        rt.expand(&root, &a, at_ms(0)),
        ExpandOutcome::Expanded { queued: true, .. }
    ));
    assert_eq!(rt.next_deadline(), Some(at_ms(200)));
    // Nothing overtakes it, and nothing spins before the lane is tried again.
    let _ = rt.expand(&root, &b, at_ms(50));
    let _ = rt.poll(Some(&root), at_ms(100));
    assert!(env.borrow().reads_for(&b).is_empty());
    refuse();
    let _ = rt.poll(Some(&root), at_ms(200));
    assert_eq!(rt.branch_status(&a), Some(BranchStatus::Queued));
    assert_eq!(rt.next_deadline(), Some(at_ms(400)));
    let update = rt.poll(Some(&root), at_ms(400));
    assert_eq!(update.started_branches, 2);
    assert_eq!(env.borrow().reads_for(&a).len(), 1);
    assert_eq!(env.borrow().reads_for(&b).len(), 1);

    // A lane that never clears ends in an error row, not an endless wait.
    let _ = rt.collapse(&a, at_ms(500));
    refuse();
    let _ = rt.expand(&root, &a, at_ms(1_000));
    for ms in (1_200..=16_200).step_by(200) {
        refuse();
        let _ = rt.poll(Some(&root), at_ms(ms));
    }
    assert!(matches!(
        rt.branch_status(&a),
        Some(BranchStatus::Failed(failure))
            if failure.kind == BranchFailureKind::Listing(ListingErrorKind::Busy)
    ));
}

#[test]
fn refresh_reads_open_folders_within_the_load_limit() {
    let fx = PreparedTreeFixture::new("refresh-lane");
    let names = ["a", "b", "c"];
    for name in names {
        fx.create_dir(&[name]);
    }
    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let root = ready_root(
        fx.root_folder(),
        Generation::from_raw_for_test(1),
        &root_snap,
        view.clone(),
    );
    let finish = |name: &str| {
        let read = env.borrow().latest_read_for(&fx.path(&[name])).unwrap();
        read.complete_ok(fx.snapshot(&[name], view.clone()));
    };
    for name in names {
        let _ = rt.expand(&root, &fx.path(&[name]), at_ms(0));
        finish(name);
    }
    let _ = rt.poll(Some(&root), at_ms(10));
    let reads = || names.map(|name| env.borrow().reads_for(&fx.path(&[name])).len());
    assert_eq!(reads(), [1, 1, 1]);
    rt.set_load_limit(1);
    let _ = rt.refresh_visible(&root, at_ms(20));
    assert_eq!(reads(), [2, 1, 1]);
    let _ = rt.poll(Some(&root), at_ms(30));
    assert_eq!(reads(), [2, 1, 1]);
    finish("a");
    let _ = rt.poll(Some(&root), at_ms(40));
    assert_eq!(reads(), [2, 2, 1]);
    // A closed folder gives up its turn.
    let _ = rt.collapse(&fx.path(&["c"]), at_ms(45));
    finish("b");
    let _ = rt.poll(Some(&root), at_ms(50));
    assert_eq!(reads(), [2, 2, 1]);
}

type FakePane = PaneListing<
    super::harness::FakeReader,
    super::harness::FakeWatcher,
    super::harness::FakeReachability,
>;

/// Folders of one share below a real root pane, and a server with two permits
/// that takes `read_ms` per read. Runs on wakes and deadlines alone: what
/// nobody asks to be called for does not happen.
struct Share {
    fx: PreparedTreeFixture,
    env: std::rc::Rc<std::cell::RefCell<super::harness::SharedFakeEnv>>,
    pane: FakePane,
    rt: TreeRuntime<FakeBranchFactory>,
    names: Vec<String>,
    read_ms: u64,
    /// Reads of these folders never answer.
    hung: Vec<PathBuf>,
    /// A cancelled worker ends this long after the cancel, if at all.
    cancel_ms: Option<u64>,
    ends: std::collections::HashMap<mdfile_core::listing::ReaderId, u64>,
    watches: Vec<super::harness::FakeWatchControl>,
    /// Somebody writes to the root folder this often.
    root_changes_every: Option<u64>,
    next_change: u64,
    now: u64,
}

impl Share {
    fn new(label: &str, folders: usize, read_ms: u64) -> Self {
        let fx = PreparedTreeFixture::new(label);
        let names: Vec<_> = (0..folders).map(|n| format!("d{n}")).collect();
        for name in &names {
            fx.create_dir(&[name]);
        }
        let (mut factory, env) = FakeBranchFactory::new();
        {
            let mut env = env.borrow_mut();
            env.remote_posix = true;
            env.permits = Some(2);
            if let PathRoot::Drive(letter) = *fx.root_folder().root() {
                env.remote_drives.insert(letter);
            }
        }
        let pane = super::BranchFactory::create_branch(
            &mut factory,
            BranchWake {
                scope_id: ScopeId(0),
                branch_id: super::BranchId(0),
            },
        );
        let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
        rt.set_load_limit(1);
        let mut share = Self {
            fx,
            env,
            pane,
            rt,
            names,
            read_ms,
            hung: vec![],
            cancel_ms: Some(20),
            ends: Default::default(),
            watches: vec![],
            root_changes_every: None,
            next_change: 0,
            now: 0,
        };
        let root = Location::folder(share.fx.root_folder().clone());
        share.pane.navigate(root, at_ms(0));
        // The first read and the catch-up after its watch started.
        share.run(2 * read_ms + 100);
        assert!(share.root_ready() && share.pane.active_read_id().is_none());
        share
    }

    fn path(&self, n: usize) -> PathBuf {
        self.fx.path(&[&self.names[n]])
    }

    fn root_ready(&self) -> bool {
        matches!(self.pane.phase(), PanePhase::Ready { .. })
    }

    fn open(&mut self, n: usize) {
        let path = self.path(n);
        self.rt.expand_for_pane(&self.pane, &path, at_ms(self.now));
        self.settle();
    }

    fn open_all(&mut self) {
        for n in 0..self.names.len() {
            self.open(n);
        }
    }

    fn refresh(&mut self) {
        let root = RootSnapshot::from_pane(&self.pane).unwrap();
        self.rt.refresh_visible(&root, at_ms(self.now));
        self.settle();
    }

    /// Everything that is due at this instant, as the window would do it.
    fn settle(&mut self) {
        let now = at_ms(self.now);
        for turn in 0.. {
            assert!(turn < 200, "spins at {} ms", self.now);
            let reads = self.env.borrow().reads.clone();
            for read in reads.iter().filter(|read| read.in_flight()) {
                let hangs = self.hung.contains(&read.path.to_path_buf());
                let end = self.ends.entry(read.id).or_insert(if hangs {
                    u64::MAX
                } else {
                    self.now + self.read_ms
                });
                if read.is_cancelled()
                    && let Some(ms) = self.cancel_ms
                {
                    *end = (*end).min(self.now + ms);
                }
                if *end <= self.now {
                    if read.is_cancelled() {
                        read.end_cancelled();
                    } else {
                        let folder = read.path.to_path_buf();
                        let rel = folder.strip_prefix(self.fx.root_path()).unwrap();
                        let rel: Vec<_> = rel.iter().map(|part| part.to_str().unwrap()).collect();
                        read.complete_ok(self.fx.snapshot(&rel, read.view.clone()));
                    }
                }
            }
            let pending = std::mem::take(&mut self.env.borrow_mut().pending_watches);
            for pending in pending {
                self.watches.push(pending.finish_ready());
            }
            self.watches.retain(|watch| !watch.is_dropped());
            let wake = self.env.borrow().pop_wake();
            if let Some(wake) = wake {
                if wake.scope_id == ScopeId(0) {
                    self.pane.poll(now);
                } else {
                    let root = RootSnapshot::from_pane(&self.pane);
                    self.rt.poll_wake(wake, root.as_ref(), now);
                }
            } else if self.pane.next_deadline().is_some_and(|at| at <= now) {
                self.pane.poll(now);
            } else if self.rt.next_deadline().is_some_and(|at| at <= now) {
                self.rt.poll_for_pane(Some(&self.pane), now);
            } else {
                return;
            }
            self.rt.sync_root_pane(Some(&self.pane), now);
        }
    }

    fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        loop {
            self.settle();
            let timers = [self.pane.next_deadline(), self.rt.next_deadline()];
            let timers = timers.into_iter().flatten().map(|at| {
                let wait = at - at_ms(0);
                wait.as_micros().div_ceil(1_000) as u64
            });
            let env = self.env.borrow();
            let reads = env.reads.iter().filter(|read| read.in_flight());
            let reads = reads.filter_map(|read| self.ends.get(&read.id).copied());
            let change = self.root_changes_every.map(|_| self.next_change);
            let next = timers.chain(reads).chain(change).min();
            drop(env);
            let Some(next) = next.filter(|next| *next <= end) else {
                self.now = end;
                return;
            };
            self.now = self.now.max(next);
            if let Some(every) = self.root_changes_every
                && self.now >= self.next_change
            {
                self.next_change = self.now + every;
                self.signal(true, false, Signal::Rescan);
            }
        }
    }

    fn signal(&mut self, root: bool, branches: bool, signal: Signal) {
        for watch in &self.watches {
            if (watch.wake.scope_id == ScopeId(0) && root)
                || (watch.wake.scope_id != ScopeId(0) && branches)
            {
                watch.emit(signal.clone());
            }
        }
    }

    fn ready(&self) -> usize {
        let ready = Some(BranchStatus::Ready);
        (0..self.names.len())
            .filter(|n| self.rt.branch_status(&self.path(*n)) == ready)
            .count()
    }

    fn reads(&self, n: usize) -> usize {
        self.env.borrow().reads_for(&self.path(n)).len()
    }

    fn root_reads(&self) -> usize {
        self.env.borrow().reads_for(self.fx.root_path()).len()
    }

    fn all_reads(&self) -> usize {
        self.env.borrow().reads.len()
    }

    fn most_by_branches(&self) -> usize {
        self.env.borrow().most_by_branches
    }
}

#[test]
fn every_open_folder_returns_after_a_dropped_share() {
    for (read_ms, root_too) in [(100, false), (300, false), (1_000, false), (300, true)] {
        let mut share = Share::new("share-return", 8, read_ms);
        share.open_all();
        share.run(20 * read_ms + 2_000);
        assert_eq!((share.ready(), share.env.borrow().in_flight()), (8, 0));
        let before = share.all_reads();
        share.signal(root_too, true, Signal::Lost);
        share.settle();
        assert_eq!(share.ready(), 0);
        share.run(29_000);
        assert_eq!(share.all_reads(), before, "no early probe");
        share.run(1_000 + 12 * read_ms + 20 * 100);
        assert_eq!(share.ready(), 8, "{read_ms} ms per read");
        assert!(share.root_ready());
        assert_eq!(share.most_by_branches(), 1);
    }
}

#[test]
fn a_full_server_does_not_use_up_a_reconnect() {
    let mut share = Share::new("share-busy-return", 4, 100);
    share.open_all();
    share.run(5_000);
    share.signal(false, true, Signal::Lost);
    // Other tabs hold both permits long after the reconnect is due.
    share.env.borrow_mut().permits = Some(0);
    share.run(40_000);
    assert_eq!(share.ready(), 0);
    let wait = share.rt.next_deadline().unwrap() - at_ms(share.now);
    assert!((1..=200).contains(&wait.as_millis()), "{wait:?}");
    share.env.borrow_mut().permits = Some(2);
    share.run(3_000);
    assert_eq!(share.ready(), 4);
}

#[test]
fn opening_folders_on_a_share_leaves_one_permit_free() {
    let mut share = Share::new("share-permit", 6, 300);
    share.open_all();
    share.run(10_000);
    assert_eq!(share.ready(), 6);
    for n in 0..6 {
        // The first read and the catch-up after its watch started.
        assert_eq!(share.reads(n), 2);
    }
    assert_eq!(share.most_by_branches(), 1);
}

#[test]
fn live_changes_on_a_share_take_turns_and_the_root_reads_first() {
    let mut share = Share::new("share-live", 4, 100);
    share.open_all();
    share.run(5_000);
    let before = share.all_reads();
    share.signal(true, false, Signal::Rescan);
    share.settle();
    share.signal(false, true, Signal::Rescan);
    share.run(90);
    assert_eq!(share.all_reads(), before + 1, "root still reads");
    share.run(2_000);
    assert_eq!(share.all_reads(), before + 5);
    assert_eq!(share.most_by_branches(), 1);
}

#[test]
fn open_folders_load_while_the_root_keeps_changing() {
    for (read_ms, every) in [(400, 300), (1_200, 1_000), (100, 300), (300, 1)] {
        let mut share = Share::new("share-busy-root", 6, read_ms);
        share.root_changes_every = Some(every);
        share.next_change = share.now;
        share.run(3 * read_ms);
        share.open_all();
        share.run(20 * (read_ms + every));
        assert_eq!(share.ready(), 6, "{read_ms} ms, a change every {every}");
        // F5 and live changes get their turn as well.
        let before = share.reads(5);
        share.refresh();
        share.run(10 * (read_ms + every));
        assert!(share.reads(5) > before);
        assert_eq!(share.most_by_branches(), 1);
        // The folder on screen was not held up.
        let elapsed = share.now;
        let root_reads = share.root_reads() as u64;
        assert!(root_reads * (read_ms + every) + 5 * read_ms >= elapsed);
    }
}

#[test]
fn folders_that_were_never_tried_return_after_a_quarantine() {
    let mut share = Share::new("share-quarantine", 5, 100);
    share.hung = vec![share.path(0)];
    share.open_all();
    share.run(16_000);
    let unreachable = |share: &Share, n: usize| {
        matches!(share.rt.branch_status(&share.path(n)),
            Some(BranchStatus::Failed(f)) if f.kind == BranchFailureKind::Listing(ListingErrorKind::Unreachable))
    };
    // No endless "Loading…" meanwhile, and nothing is read.
    assert!((1..5).all(|n| unreachable(&share, n)));
    share.run(28_000);
    assert!((1..5).all(|n| unreachable(&share, n) && share.reads(n) == 0));
    let wait = share.rt.next_deadline().unwrap() - at_ms(share.now);
    assert!((1..=1_000).contains(&wait.as_millis()), "{wait:?}");
    share.run(3_000);
    assert_eq!(share.ready(), 4);
    // The one that timed out was tried. It waits for F5.
    assert_eq!(share.reads(0), 1);
    share.hung.clear();
    share.refresh();
    share.run(1_000);
    assert_eq!(share.ready(), 5);
    assert_eq!(share.most_by_branches(), 1);
    assert!(share.root_ready());
}

#[test]
fn a_closed_folder_keeps_its_permit_until_its_read_ends() {
    let mut share = Share::new("share-closed", 2, 5_000);
    share.cancel_ms = Some(700);
    share.open(0);
    share.run(100);
    let path = share.path(0);
    share.rt.collapse(&path, at_ms(share.now));
    share.settle();
    share.open(1);
    // The root finds the other permit free.
    share.signal(true, false, Signal::Rescan);
    share.settle();
    assert!(share.pane.active_read_id().is_some());
    assert_eq!(share.reads(1), 0);
    share.run(12_000);
    assert_eq!(share.most_by_branches(), 1);
    assert!(share.reads(1) >= 1);
    share.run(12_000);
    assert_eq!(share.ready(), 1);
}

#[test]
fn a_worker_that_never_ends_does_not_stop_the_other_folders() {
    let mut share = Share::new("share-stuck", 5, 100);
    share.cancel_ms = None;
    share.hung = vec![share.path(0)];
    share.open(0);
    let path = share.path(0);
    share.rt.collapse(&path, at_ms(share.now));
    for n in 1..5 {
        share.open(n);
    }
    share.run(14_000);
    assert_eq!(share.reads(1), 0);
    share.run(3_000);
    assert_eq!(share.ready(), 4);
    assert_eq!(share.most_by_branches(), 2);
}

#[test]
fn a_stuck_worker_is_given_up_while_another_tab_is_in_front() {
    for (through_a_local_folder, closed_first) in [(false, false), (true, false), (false, true)] {
        let mut share = Share::new("share-stuck-away", 2, 100);
        share.cancel_ms = None;
        share.hung = vec![share.path(0)];
        share.open(0);
        if closed_first {
            // No branch is left to leave, only its worker.
            let path = share.path(0);
            share.rt.collapse(&path, at_ms(share.now));
        }
        share.rt.leave_tree(at_ms(share.now));
        if through_a_local_folder {
            let local = PreparedTreeFixture::new("stuck-away-local");
            let source = SyntheticSource::new(local.root_path().to_path_buf(), vec![]);
            let generation = share.pane.generation();
            let view = CompactView::default();
            let root = ready_root(local.root_folder(), generation, &source, view);
            share.now += 1_000;
            share.rt.sync_root(Some(&root), at_ms(share.now));
            share.rt.poll(Some(&root), at_ms(share.now));
        }
        // A minute later the user is back and opens the next folder.
        share.now += 60_000;
        share.settle();
        share.open(1);
        share.run(500);
        assert_eq!(
            share.ready(),
            1,
            "through a local folder: {through_a_local_folder}, closed first: {closed_first}"
        );
    }
}

#[test]
fn saved_rows_wait_for_folders_whose_share_does_not_answer() {
    let mut share = Share::new("share-waiting", 2, 100);
    share.open(0);
    share.run(1_000);
    assert!(!share.rt.waiting_for_rows());
    // Lost: it waits for its reconnect, and then for that read.
    share.signal(false, true, Signal::Lost);
    share.settle();
    assert_eq!(share.ready(), 0);
    assert!(share.rt.waiting_for_rows());
    share.hung = vec![share.path(0)];
    share.run(35_000);
    assert_eq!((share.ready(), share.env.borrow().in_flight()), (0, 1));
    assert!(share.rt.waiting_for_rows());

    // Its first read never answered. Only the user asks again.
    let mut share = Share::new("share-waiting-first", 1, 100);
    share.hung = vec![share.path(0)];
    share.open(0);
    share.run(16_000);
    let status = share.rt.branch_status(&share.path(0));
    assert!(matches!(status, Some(BranchStatus::Failed(_))));
    assert!(share.rt.waiting_for_rows());
    share.hung.clear();
    share.run(30_000);
    share.refresh();
    share.run(1_000);
    assert_eq!(share.ready(), 1);
    assert!(!share.rt.waiting_for_rows());

    // An answer, even a refusal, ends the wait.
    let mut share = Share::new("share-refused", 1, 100);
    share.open(0);
    let read = share.env.borrow().latest_read_for(&share.path(0)).unwrap();
    read.complete_err(io::ErrorKind::PermissionDenied.into());
    share.settle();
    let status = share.rt.branch_status(&share.path(0));
    assert!(matches!(status, Some(BranchStatus::Failed(_))));
    assert!(!share.rt.waiting_for_rows());
}

#[test]
fn one_folder_opened_during_a_quarantine_is_read_when_it_ends() {
    let mut share = Share::new("share-quarantine-one", 2, 100);
    share.hung = vec![share.path(0)];
    share.open(0);
    share.run(16_000);
    share.open(1);
    assert_eq!((share.ready(), share.reads(1)), (0, 0));
    let wait = share.rt.next_deadline().expect("asks again by itself") - at_ms(share.now);
    assert!((1..=1_000).contains(&wait.as_millis()), "{wait:?}");
    share.run(28_000);
    assert_eq!(share.reads(1), 0);
    share.run(3_000);
    assert_eq!(share.ready(), 1);
    assert_eq!(share.most_by_branches(), 1);
}

#[test]
fn giving_up_one_worker_does_not_free_the_permit_of_the_next() {
    let mut share = Share::new("share-stuck-ended", 3, 5_000);
    share.cancel_ms = None;
    share.hung = vec![share.path(0)];
    let close = |share: &mut Share, n: usize| {
        let path = share.path(n);
        share.rt.collapse(&path, at_ms(share.now));
        share.settle();
    };
    let held = |share: &Share| share.env.borrow().held_by_branches();
    share.open(0);
    close(&mut share, 0);
    share.open(1);
    share.run(15_100);
    assert_eq!((share.reads(1), held(&share)), (1, 2));
    // The stuck worker ends after all, then its successor hangs and is closed.
    let stuck = share.env.borrow().latest_read_for(&share.path(0)).unwrap();
    share.ends.insert(stuck.id, share.now);
    share.settle();
    assert_eq!(held(&share), 1);
    let next = share.env.borrow().latest_read_for(&share.path(1)).unwrap();
    share.ends.insert(next.id, u64::MAX);
    close(&mut share, 1);
    share.open(2);
    share.run(14_000);
    assert_eq!((share.reads(2), held(&share)), (0, 1));
    // It has its own 15 s.
    share.run(2_000);
    assert_eq!((share.reads(2), held(&share)), (1, 2));
}

#[test]
fn f5_on_a_failed_share_folder_waits_for_the_server_and_keeps_its_message() {
    let mut share = Share::new("share-f5", 1, 100);
    let path = share.path(0);
    share.open_all();
    let read = share.env.borrow().latest_read_for(&path).unwrap();
    read.complete_err(io::ErrorKind::TimedOut.into());
    share.settle();
    let failed = share.rt.branch_status(&path);
    assert!(matches!(failed, Some(BranchStatus::Failed(_))));
    // The timeout quarantined the server for 30 s. F5 is kept, not lost.
    share.refresh();
    share.run(29_000);
    assert_eq!(share.reads(0), 1);
    share.env.borrow_mut().permits = Some(0);
    share.run(3_000);
    assert_eq!(share.rt.branch_status(&path), failed);
    share.env.borrow_mut().permits = Some(2);
    share.run(1_000);
    assert_eq!(share.ready(), 1);
}

#[test]
fn a_folder_without_a_watch_is_still_kept_up_to_date() {
    let fx = PreparedTreeFixture::new("unwatched");
    fx.create_dir(&["a"]);
    let view = CompactView::default();
    let root_snap = fx.snapshot(&[], view.clone());
    let (factory, env) = FakeBranchFactory::new();
    let mut rt = TreeRuntime::with_factory(factory, TreeLimits::default());
    let generation = Generation::from_raw_for_test(1);
    let root = ready_root(fx.root_folder(), generation, &root_snap, view.clone());
    let a = fx.path(&["a"]);
    let _ = rt.expand(&root, &a, at_ms(0));
    let mut reads = vec![];
    for sec in 1..=100 {
        let env = env.borrow();
        if let Some(read) = env.latest_read_for(&a).filter(|read| read.in_flight()) {
            reads.push(sec);
            read.complete_ok(fx.snapshot(&["a"], view.clone()));
        }
        for watch in env.watches_for(&a) {
            watch.finish_err(io::Error::new(io::ErrorKind::WouldBlock, "limit reached"));
        }
        drop(env);
        let _ = rt.poll(Some(&root), at_secs(sec));
    }
    assert!(reads.len() >= 3, "read at {reads:?}");
    // One registration attempt goes with each later scan, not a busy loop.
    assert!(env.borrow().watches_for(&a).len() <= 3 + reads.len());
    assert_eq!(rt.branch_status(&a), Some(BranchStatus::Ready));
    // It is watched again once a slot is free.
    env.borrow().latest_watch_for(&a).unwrap();
    for sec in 101..=140 {
        let env = env.borrow();
        if let Some(read) = env.latest_read_for(&a).filter(|read| read.in_flight()) {
            read.complete_ok(fx.snapshot(&["a"], view.clone()));
        }
        if let Some(watch) = env.latest_watch_for(&a) {
            watch.finish_ready();
        }
        drop(env);
        let _ = rt.poll(Some(&root), at_secs(sec));
    }
    assert_eq!(rt.branch_watch_status(&a), Some(&WatchStatus::Active));
}

#[test]
fn open_folders_leave_watches_for_renewal_and_other_tabs() {
    // `MAX_OWNERS` in the toolkit's dirwatch backend.
    const PROCESS_WATCHES: usize = 64;
    let limit = TreeLimits::default().max_expanded_branches;
    assert!(2 * limit + 16 <= PROCESS_WATCHES);
}
