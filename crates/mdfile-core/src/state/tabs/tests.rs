use super::*;
use crate::location::PathRoot;
use OpenMode::{Background, Foreground};

fn local(name: &str) -> FolderPath {
    FolderPath::new(PathRoot::Drive('C'), vec![name.into()])
}

fn folder(name: &str) -> TabDescriptor {
    TabDescriptor::folder(local(name))
}

fn ids(win: &WindowState) -> Vec<TabId> {
    win.tabs().iter().map(TabState::id).collect()
}

#[test]
fn hidden_replay_only_updates_the_parked_residency_and_preserves_disarm() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    let home = win.active_tab().id();
    let folder_id = win.open_tab(folder("same"), Foreground, now);
    let (id, _) = win.take_listing_changes(now).load.unwrap();
    let mut saved = win.active_tab().active_pane().unwrap().clone();
    saved.selection.cursor = Some("changed".into());
    saved.scroll.top = Some("anchor".into());
    win.set_activation_blocked(true);
    assert!(!win.update_hidden_bookmark(id, saved.clone()));
    win.activate(home, now);
    let mut wrong = saved.clone();
    wrong.descriptor = folder("other");
    assert!(!win.update_hidden_bookmark(id, wrong));
    assert!(win.update_hidden_bookmark(id, saved.clone()));
    win.activate(folder_id, now + KEEP_INACTIVE);
    let current = win.active_tab().active_pane().unwrap();
    assert!(current.activation_blocked);
    assert_eq!(current.selection, saved.selection);
    assert_eq!(current.scroll, saved.scroll);
    let (next, _) = win.take_listing_changes(now + KEEP_INACTIVE).load.unwrap();
    assert_ne!(id, next);
    win.activate(home, now + KEEP_INACTIVE);
    assert!(!win.update_hidden_bookmark(id, saved));
}

#[test]
fn retire_only_affected_live_and_closed_bookmarks() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    for name in ["keep", "replace", "closed"] {
        let id = win.open_tab(folder(name), Foreground, now);
        let (residency, _) = win.take_listing_changes(now).load.unwrap();
        let mut pane = win.active_tab().active_pane().unwrap().clone();
        pane.selection.cursor = Some("same".into());
        pane.scroll.top = Some("same".into());
        assert!(win.commit_active_pane(residency, pane));
        if name == "closed" {
            assert_eq!(win.close_tab(id, now), CloseOutcome::Closed);
        }
    }
    win.retire_bookmarks(|f| f != &local("keep"));
    win.reopen(now).unwrap();
    assert!(
        win.tabs()[1]
            .active_pane()
            .unwrap()
            .selection
            .cursor
            .is_some()
    );
    for tab in &win.tabs()[2..] {
        let pane = tab.active_pane().unwrap();
        assert!(pane.activation_blocked);
        assert_eq!(pane.selection, SelectionState::default());
        assert_eq!(pane.scroll, ScrollState::default());
    }
}

#[test]
fn restore_twenty_only_claims_the_visible_folder() {
    let saved: Vec<_> = (0..20)
        .map(|i| match i {
            0 | 19 => TabDescriptor::folder(FolderPath::new(
                PathRoot::unc("dead", "share"),
                vec![i.to_string()],
            )),
            _ => folder(&i.to_string()),
        })
        .collect();
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    win.restore_tabs(saved.clone(), 2, None);
    assert_eq!(win.tabs().len(), 20);
    assert_eq!(win.active_index(), 2);
    let first = win.tabs()[0].id();
    let (id, load) = win.take_listing_changes(now).load.unwrap();
    assert_eq!(id.tab, win.active_tab().id());
    assert_eq!(load.folder, local("2"));
    assert!(win.take_listing_changes(now).load.is_none());
    assert_eq!(win.tabs().iter().filter(|t| t.is_resident()).count(), 1);
    assert!(win.activate(first, now));
    let (unc, load) = win.take_listing_changes(now).load.unwrap();
    assert!(load.folder.is_unc());
    assert!(!win.tabs()[19].is_resident());

    win.restore_tabs(saved.clone(), 0, Some(local("explicit")));
    assert_eq!(win.tabs().len(), 21);
    assert_eq!(win.active_index(), 20);
    assert!(!win.activate(first, now));
    let changes = win.take_listing_changes(now);
    assert_eq!(changes.release, [unc, id]);
    assert_eq!(changes.load.unwrap().1.folder, local("explicit"));
    for (tab, descriptor) in win.tabs().iter().zip(saved) {
        assert_eq!(tab.active_pane().unwrap().descriptor, descriptor);
        assert!(!tab.is_resident());
    }
}

#[test]
fn empty_restore_and_invalid_saved_index_have_a_live_fallback() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    win.restore_tabs([], usize::MAX, None);
    assert_eq!(
        win.active_tab().active_pane().unwrap().descriptor,
        TabDescriptor::Home
    );
    assert!(win.take_listing_changes(now).load.is_none());
    win.restore_tabs([], 0, Some(local("only")));
    assert_eq!(win.tabs().len(), 1);
    assert_eq!(
        win.take_listing_changes(now).load.unwrap().1.folder,
        local("only")
    );
    win.restore_tabs([folder("one"), folder("two")], 2, None);
    assert_eq!(win.active_index(), 0);
}

#[test]
fn reorder_wrap_and_close_follow_identity_even_for_equal_paths() {
    let now = Instant::now();
    let mut win = WindowState::new(WindowKey(1));
    let home = win.active_tab().id();
    let a = win.open_tab(folder("same"), Foreground, now);
    let b = win.open_tab(folder("same"), Background, now);
    let first = win.take_listing_changes(now).load.unwrap().0;
    assert_eq!(first.tab, a);
    assert!(win.reorder(b, 0));
    assert!(!win.reorder(a, 3));
    assert_eq!(ids(&win), [b, home, a]);
    assert_eq!(win.active_tab().id(), a);
    win.next_tab(now);
    assert_eq!(win.take_listing_changes(now).load.unwrap().0.tab, b);
    win.previous_tab(now);
    assert_eq!(win.active_tab().id(), a);
    assert!(win.take_listing_changes(now).load.is_none());
    assert_eq!(win.close_tab(a, now), CloseOutcome::Closed);
    assert_eq!(win.take_listing_changes(now).release, [first]);
    assert_eq!(win.active_tab().id(), home);
    assert_eq!(win.close_tab(a, now), CloseOutcome::Stale);
    assert!(win.duplicate(a, now).is_none());
    assert_eq!(win.close_tab(home, now), CloseOutcome::Closed);
    assert_eq!(win.close_tab(b, now), CloseOutcome::LastTab);
    assert_eq!(ids(&win), [b]);
    assert_eq!(win.next_eviction(), None);
    win.previous_tab(now);
    assert_eq!(win.active_tab().id(), b);
}

#[test]
fn bulk_close_preserves_surviving_focus_and_reopens_lifo_with_new_ids() {
    let now = Instant::now();
    let mut win = WindowState::new(WindowKey(1));
    let home = win.active_tab().id();
    let a = win.open_tab(folder("a"), Foreground, now);
    let b = win.open_tab(folder("b"), Background, now);
    let c = win.open_tab(folder("c"), Background, now);
    win.close_right(b, now);
    assert_eq!(win.active_tab().id(), a);
    assert_eq!(ids(&win), [home, a, b]);
    win.close_others(b, now);
    assert_eq!(ids(&win), [b]);
    win.close_others(a, now);
    win.close_right(c, now);
    assert_eq!(ids(&win), [b]);
    for expected in [TabDescriptor::Home, folder("a"), folder("c")] {
        let new = win.reopen(now).unwrap();
        assert!(new > c);
        assert_eq!(win.active_tab().id(), new);
        assert_eq!(win.active_tab().active_pane().unwrap().descriptor, expected);
    }
    assert!(!win.can_reopen());
    assert_eq!(win.reopen(now), None);
    win.close_right(b, now);
    assert_eq!(win.active_tab().id(), b);
}

#[test]
fn reactivation_resets_eviction_and_duplicate_has_independent_bookmarks() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut win = WindowState::new(WindowKey(1));
    let original = win.open_tab(
        TabDescriptor::Folder(Tab {
            folder: local("work"),
            view: View::Details,
            sort: Sort {
                column: Column::Modified,
                descending: true,
            },
        }),
        Foreground,
        start,
    );
    let request = win.take_listing_changes(start).load.unwrap();
    let mut pane = win.active_tab().active_pane().unwrap().clone();
    pane.selection.selected = Arc::from([OsString::from("résumé")]);
    pane.selection.cursor = Some("résumé".into());
    pane.selection.anchor = Some("first".into());
    pane.scroll.top = Some("anchor".into());
    pane.scroll.offset = 2.5;
    pane.scroll.horizontal = 31.25;
    pane.scroll.vertical = 92.5;
    let saved = pane.clone();
    assert!(win.commit_active_pane(request.0, pane));
    let copy = win.duplicate(original, at(5)).unwrap();
    let copy_id = win.take_listing_changes(at(5)).load.unwrap().0;
    assert_eq!(copy_id.tab, copy);
    assert_eq!(win.active_tab().active_pane(), Some(&saved));
    let mut edited = saved.clone();
    edited.selection = SelectionState::default();
    assert!(!win.commit_active_pane(request.0, edited.clone()));
    assert!(win.commit_active_pane(copy_id, edited));
    assert_eq!(win.next_eviction(), Some(at(65)));
    win.activate(original, at(64));
    assert!(win.take_listing_changes(at(64)).load.is_none());
    win.activate(copy, at(65));
    assert_eq!(win.next_eviction(), Some(at(125)));
    assert!(
        win.take_listing_changes(at(125) - Duration::from_nanos(1))
            .release
            .is_empty()
    );
    assert_eq!(win.take_listing_changes(at(125)).release, [request.0]);
    assert!(win.take_listing_changes(at(999)).release.is_empty());
    assert!(win.active_tab().is_resident());
    win.activate(original, at(999));
    assert_eq!(win.take_listing_changes(at(999)).load.unwrap().1, request.1);
    assert_eq!(win.active_tab().active_pane(), Some(&saved));
}

#[test]
fn home_releases_the_previous_runtime_before_reentering_the_same_folder() {
    let now = Instant::now();
    let mut win = WindowState::new(WindowKey(1));
    let tab = win.open_tab(folder("a"), Foreground, now);
    let (old, folder) = win.take_listing_changes(now).load.unwrap();
    assert!(win.commit_active_pane(old, PaneState::default()));
    assert!(!win.is_active_residency(old));
    assert!(win.open_from_home(tab, folder.clone()));
    assert!(!win.open_from_home(tab, folder));
    let changes = win.take_listing_changes(now);
    assert_eq!(changes.release, [old]);
    assert_ne!(changes.load.unwrap().0, old);
}

#[test]
fn old_completion_after_reload() {
    let start = Instant::now();
    let due = start + Duration::from_secs(60);
    let mut win = WindowState::new(WindowKey(1));
    let a = win.open_tab(folder("a"), Foreground, start);
    let old = win.take_listing_changes(start).load.unwrap();
    win.open_tab(TabDescriptor::Home, Foreground, start);
    assert_eq!(win.take_listing_changes(due).release, [old.0]);
    win.activate(a, due);
    let current = win.take_listing_changes(due).load.unwrap();
    assert_eq!(old.0.tab, current.0.tab);
    assert_eq!(old.1, current.1);
    assert_ne!(old.0, current.0);
    assert!(!win.is_active_residency(old.0));
    assert!(win.is_active_residency(current.0));
    let mut pane = win.active_tab().active_pane().unwrap().clone();
    pane.scroll.horizontal = 10.0;
    assert!(!win.commit_active_pane(old.0, pane.clone()));
    assert_eq!(
        win.active_tab().active_pane().unwrap().scroll.horizontal,
        0.0
    );
    assert!(win.commit_active_pane(current.0, pane));
    assert_eq!(
        win.active_tab().active_pane().unwrap().scroll.horizontal,
        10.0
    );
}

#[test]
fn delayed_timer_before_activation() {
    let start = Instant::now();
    let mut win = WindowState::new(WindowKey(1));
    let a = win.open_tab(folder("a"), Foreground, start);
    let request = win.take_listing_changes(start).load.unwrap();
    win.open_tab(folder("b"), Foreground, start);
    let second = win.take_listing_changes(start).load.unwrap().0;
    win.open_tab(TabDescriptor::Home, Foreground, start);
    let due = start + Duration::from_secs(60);
    win.activate(a, due);
    assert!(!win.is_active_residency(request.0));
    let changes = win.take_listing_changes(due);
    assert_eq!(changes.release, [request.0, second]);
    let (fresh, load) = changes.load.unwrap();
    assert_eq!(load, request.1);
    assert_ne!(fresh, request.0);
    let late_timer = win.take_listing_changes(due + Duration::from_secs(1));
    assert!(late_timer.release.is_empty());
    assert!(late_timer.load.is_none());
    assert!(win.is_active_residency(fresh));
}

#[test]
fn delayed_timer_before_close() {
    let start = Instant::now();
    let late = start + Duration::from_secs(61);
    for action in ["single", "others", "right"] {
        let mut win = WindowState::new(WindowKey(1));
        let a = win.open_tab(folder("a"), Foreground, start);
        let request = win.take_listing_changes(start).load.unwrap();
        let b = win.open_tab(folder("b"), Foreground, start);
        let closed = win.take_listing_changes(start).load.unwrap().0;
        match action {
            "single" => assert_eq!(win.close_tab(b, late), CloseOutcome::Closed),
            "others" => win.close_others(a, late),
            _ => win.close_right(a, late),
        }
        assert!(!win.is_active_residency(request.0));
        let changes = win.take_listing_changes(late);
        assert_eq!(changes.release, [closed, request.0]);
        let (fresh, load) = changes.load.unwrap();
        assert_eq!(load, request.1);
        assert_ne!(fresh, request.0);
        assert_eq!(win.next_eviction(), None);
    }
}

#[test]
fn matching_local_ids_do_not_share_residency_or_closed_history() {
    let now = Instant::now();
    let mut left = WindowState::new(WindowKey(1));
    let mut right = WindowState::new(WindowKey(2));
    let a = left.open_tab(folder("left"), Foreground, now);
    let b = right.open_tab(folder("right"), Foreground, now);
    assert_eq!(a, b);
    let (left_id, load) = left.take_listing_changes(now).load.unwrap();
    assert_eq!(load.folder, local("left"));
    assert!(!right.active_tab().is_resident());
    assert_eq!(left.close_tab(a, now), CloseOutcome::Closed);
    assert!(right.reopen(now).is_none());
    let (right_id, load) = right.take_listing_changes(now).load.unwrap();
    assert_eq!(load.folder, local("right"));
    assert_ne!(left_id, right_id);
    assert!(!right.commit_active_pane(left_id, PaneState::default()));
    assert!(right.is_active_residency(right_id));
    let reopened = left.reopen(now).unwrap();
    assert_ne!(reopened, a);
    let changes = left.take_listing_changes(now);
    assert_eq!(changes.release, [left_id]);
    assert_eq!(changes.load.unwrap().0.tab, reopened);
}

fn descriptors(tab: &TabState) -> Vec<TabDescriptor> {
    tab.panes.iter().map(|p| p.descriptor.clone()).collect()
}

/// Commit `name` in whichever pane the calls mean now.
fn visit(win: &mut WindowState, name: &str, now: Instant) -> ResidencyId {
    let id = match win.take_listing_changes(now).load {
        Some((id, _)) => id,
        None => win.active_tab().slot().listing.as_ref().unwrap().id,
    };
    let pane = PaneState {
        descriptor: folder(name),
        ..Default::default()
    };
    assert!(win.commit_active_pane(id, pane));
    id
}

#[test]
fn a_split_starts_on_the_same_folder_and_later_returns_to_its_own() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    win.open_tab(folder("left"), Foreground, now);
    let left = visit(&mut win, "left", now);
    assert!(win.split());
    assert!(!win.split(), "never three");
    assert_eq!(win.active_tab().active_pane, 1);
    assert_eq!(
        descriptors(win.active_tab()),
        [folder("left"), folder("left")]
    );
    let right = visit(&mut win, "right", now);
    assert_ne!(left.pane, right.pane);

    // Closing the right pane from the left one.
    assert!(win.focus_other_pane());
    assert!(win.is_active_residency(left));
    assert!(win.unsplit(false));
    assert!(!win.unsplit(false));
    assert_eq!(win.take_listing_changes(now).release, [right]);
    assert!(win.is_active_residency(left));
    assert!(win.split());
    assert_eq!(
        descriptors(win.active_tab()),
        [folder("left"), folder("right")]
    );

    // A closed left pane comes back on the left.
    win.focus_other_pane();
    assert!(win.unsplit(true));
    assert_eq!(descriptors(win.active_tab()), [folder("right")]);
    win.split();
    assert_eq!(win.active_tab().active_pane, 0);
    assert_eq!(
        descriptors(win.active_tab()),
        [folder("left"), folder("right")]
    );
}

#[test]
fn swapped_panes_keep_their_listings_and_the_focus_stays_with_its_folder() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    win.open_tab(folder("a"), Foreground, now);
    let a = visit(&mut win, "a", now);
    win.split();
    let b = visit(&mut win, "b", now);
    assert!(win.swap_panes());
    assert_eq!(descriptors(win.active_tab()), [folder("b"), folder("a")]);
    assert!(win.is_active_residency(b));
    win.focus_other_pane();
    assert!(win.is_active_residency(a));
    assert!(win.take_listing_changes(now).release.is_empty());
}

#[test]
fn both_panes_wait_expire_and_reload_with_their_tab() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    let home = win.active_tab().id();
    let tab = win.open_tab(folder("a"), Foreground, now);
    let a = visit(&mut win, "a", now);
    win.split();
    let b = visit(&mut win, "b", now);
    win.activate(home, now);
    assert_eq!(win.next_eviction(), Some(now + KEEP_INACTIVE));
    // A hidden pane that is not the focused one can still finish an edit.
    let saved = PaneState {
        descriptor: folder("a"),
        scroll: ScrollState {
            top: Some("row".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(win.update_hidden_bookmark(a, saved.clone()));
    win.activate(tab, now);
    assert_eq!(win.next_eviction(), None);
    assert_eq!(win.active_tab().panes[0], saved);
    win.activate(home, now);
    let late = now + KEEP_INACTIVE;
    win.defer_eviction(a, late, late + Duration::from_millis(1));
    assert_eq!(win.take_listing_changes(late).release, [b]);
    win.activate(tab, late + Duration::from_millis(1));
    let changes = win.take_listing_changes(late);
    assert_eq!(changes.release, [a]);
    let (again, _) = changes.load.unwrap();
    assert_eq!(again.pane, b.pane);
    assert!(win.visit_other_pane());
    assert_eq!(win.take_listing_changes(late).load.unwrap().0.pane, a.pane);
    win.visit_other_pane();
}

#[test]
fn visiting_the_other_pane_never_moves_the_focus_in_a_session() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    assert!(!win.visit_other_pane(), "nothing to visit");
    win.open_tab(folder("a"), Foreground, now);
    visit(&mut win, "a", now);
    win.split();
    visit(&mut win, "b", now);
    win.set_split_ratio(250);
    let saved = |win: &WindowState| {
        let tabs: Vec<_> = win.session_tabs().cloned().collect();
        (tabs, win.session_splits().collect::<Vec<_>>())
    };
    let before = saved(&win);
    assert_eq!(before.0, [TabDescriptor::Home, folder("b")]);
    let half = SavedSplit {
        other: folder("a"),
        active_right: true,
        ratio: 250,
    };
    assert_eq!(before.1, [(1, half)]);
    win.visit_other_pane();
    assert_eq!(saved(&win), before);
    // A failed replacement of the visited pane keeps its last good folder.
    win.defer_active_visit();
    visit(&mut win, "gone", now);
    assert_eq!(saved(&win), before);
    assert!(win.confirm_active_visit());
    win.visit_other_pane();
    assert_eq!(saved(&win).1[0].1.other, folder("gone"));
    assert!(!win.confirm_active_visit());

    let (tabs, splits) = before;
    let mut next = WindowState::new(WindowKey(2));
    next.restore_tabs(tabs.clone(), 1, None);
    for (index, split) in splits.clone() {
        next.restore_split(index, split);
    }
    assert_eq!(saved(&next), (tabs, splits));
    assert_eq!(next.active_tab().active_pane, 1);
}

#[test]
fn a_duplicate_and_a_reopened_tab_keep_both_panes() {
    let mut win = WindowState::new(WindowKey(1));
    let now = Instant::now();
    let tab = win.open_tab(folder("a"), Foreground, now);
    visit(&mut win, "a", now);
    win.split();
    visit(&mut win, "b", now);
    win.focus_other_pane();
    win.set_split_ratio(300);
    let copy = win.duplicate(tab, now).unwrap();
    let both = [folder("a"), folder("b")];
    let same = |win: &WindowState| {
        let tab = win.active_tab();
        assert_eq!(descriptors(tab), both);
        assert_eq!((tab.active_pane, tab.split_ratio()), (0, 300));
        assert!(!tab.is_resident());
    };
    same(&win);
    let _ = win.close_tab(copy, now);
    let _ = win.close_tab(tab, now);
    assert_eq!(win.take_listing_changes(now).release.len(), 2);
    win.retire_bookmarks(|f| f == &local("b"));
    win.reopen(now);
    same(&win);
    assert!(win.active_tab().panes[1].activation_blocked);
    win.reopen(now);
    same(&win);
}
