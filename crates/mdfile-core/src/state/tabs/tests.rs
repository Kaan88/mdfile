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
    let mut win = WindowState::new();
    win.restore_tabs(saved.clone(), 2, None);
    assert_eq!(win.tabs().len(), 20);
    assert_eq!(win.active_index(), 2);
    let first = win.tabs()[0].id();
    let (id, load) = win.take_active_load().unwrap();
    assert_eq!(id, win.active_tab().id());
    assert_eq!(load.folder, local("2"));
    assert!(win.take_active_load().is_none());
    assert_eq!(win.tabs().iter().filter(|t| t.is_resident()).count(), 1);
    assert!(win.activate(first, Instant::now()));
    assert!(win.take_active_load().unwrap().1.folder.is_unc());
    assert!(!win.tabs()[19].is_resident());

    win.restore_tabs(saved.clone(), 0, Some(local("explicit")));
    assert_eq!(win.tabs().len(), 21);
    assert_eq!(win.active_index(), 20);
    assert!(!win.activate(first, Instant::now()));
    assert_eq!(win.take_active_load().unwrap().1.folder, local("explicit"));
    for (tab, descriptor) in win.tabs().iter().zip(saved) {
        assert_eq!(tab.active_pane().unwrap().descriptor, descriptor);
        assert!(!tab.is_resident());
    }
}

#[test]
fn empty_restore_and_invalid_saved_index_have_a_live_fallback() {
    let mut win = WindowState::default();
    win.restore_tabs([], usize::MAX, None);
    assert_eq!(
        win.active_tab().active_pane().unwrap().descriptor,
        TabDescriptor::Home
    );
    assert!(win.take_active_load().is_none());
    win.restore_tabs([], 0, Some(local("only")));
    assert_eq!(win.tabs().len(), 1);
    assert_eq!(win.take_active_load().unwrap().1.folder, local("only"));
    win.restore_tabs([folder("one"), folder("two")], 2, None);
    assert_eq!(win.active_index(), 0);
}

#[test]
fn reorder_wrap_and_close_follow_identity_even_for_equal_paths() {
    let now = Instant::now();
    let mut win = WindowState::new();
    let home = win.active_tab().id();
    let a = win.open_tab(folder("same"), Foreground, now);
    let b = win.open_tab(folder("same"), Background, now);
    assert_eq!(win.take_active_load().unwrap().0, a);
    assert!(win.reorder(b, 0));
    assert!(!win.reorder(a, 3));
    assert_eq!(ids(&win), [b, home, a]);
    assert_eq!(win.active_tab().id(), a);
    win.next_tab(now);
    assert_eq!(win.take_active_load().unwrap().0, b);
    win.previous_tab(now);
    assert_eq!(win.active_tab().id(), a);
    assert!(win.take_active_load().is_none());
    assert_eq!(win.close_tab(a), CloseOutcome::Closed);
    assert_eq!(win.active_tab().id(), home);
    assert_eq!(win.close_tab(a), CloseOutcome::Stale);
    assert!(win.duplicate(a, now).is_none());
    assert_eq!(win.close_tab(home), CloseOutcome::Closed);
    assert_eq!(win.close_tab(b), CloseOutcome::LastTab);
    assert_eq!(ids(&win), [b]);
    assert_eq!(win.next_eviction(), None);
    win.previous_tab(now);
    assert_eq!(win.active_tab().id(), b);
}

#[test]
fn bulk_close_preserves_surviving_focus_and_reopens_lifo_with_new_ids() {
    let now = Instant::now();
    let mut win = WindowState::new();
    let home = win.active_tab().id();
    let a = win.open_tab(folder("a"), Foreground, now);
    let b = win.open_tab(folder("b"), Background, now);
    let c = win.open_tab(folder("c"), Background, now);
    win.close_right(b);
    assert_eq!(win.active_tab().id(), a);
    assert_eq!(ids(&win), [home, a, b]);
    win.close_others(b);
    assert_eq!(ids(&win), [b]);
    win.close_others(a);
    win.close_right(c);
    assert_eq!(ids(&win), [b]);
    for expected in [TabDescriptor::Home, folder("a"), folder("c")] {
        let new = win.reopen(now).unwrap();
        assert!(new > c);
        assert_eq!(win.active_tab().id(), new);
        assert_eq!(win.active_tab().active_pane().unwrap().descriptor, expected);
    }
    assert!(!win.can_reopen());
    assert_eq!(win.reopen(now), None);
    win.close_right(b);
    assert_eq!(win.active_tab().id(), b);
}

#[test]
fn reactivation_resets_eviction_and_duplicate_has_independent_bookmarks() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut win = WindowState::new();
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
    let request = win.take_active_load().unwrap();
    let mut pane = win.active_tab().active_pane().unwrap().clone();
    pane.selection.selected = Arc::from([OsString::from("résumé")]);
    pane.scroll.top = Some("anchor".into());
    pane.scroll.offset = 2.5;
    let saved = pane.clone();
    assert!(win.commit_active_pane(original, pane));
    let copy = win.duplicate(original, at(5)).unwrap();
    assert_eq!(win.take_active_load().unwrap().0, copy);
    assert_eq!(win.active_tab().active_pane(), Some(&saved));
    let mut edited = saved.clone();
    edited.selection = SelectionState::default();
    assert!(!win.commit_active_pane(original, edited.clone()));
    assert!(win.commit_active_pane(copy, edited));
    assert_eq!(win.next_eviction(), Some(at(65)));
    win.activate(original, at(64));
    assert!(win.take_active_load().is_none());
    win.activate(copy, at(65));
    assert_eq!(win.next_eviction(), Some(at(125)));
    assert!(
        win.evict_inactive(at(125) - Duration::from_nanos(1))
            .is_empty()
    );
    assert_eq!(win.evict_inactive(at(125)), [original]);
    assert!(win.evict_inactive(at(999)).is_empty());
    assert!(win.active_tab().is_resident());
    win.activate(original, at(999));
    assert_eq!(win.take_active_load(), Some(request));
    assert_eq!(win.active_tab().active_pane(), Some(&saved));
}

#[test]
fn matching_local_ids_do_not_share_residency_or_closed_history() {
    let now = Instant::now();
    let mut left = WindowState::new();
    let mut right = WindowState::new();
    let a = left.open_tab(folder("left"), Foreground, now);
    let b = right.open_tab(folder("right"), Foreground, now);
    assert_eq!(a, b);
    assert_eq!(left.take_active_load().unwrap().1.folder, local("left"));
    assert!(!right.active_tab().is_resident());
    assert_eq!(left.close_tab(a), CloseOutcome::Closed);
    assert!(right.reopen(now).is_none());
    assert_eq!(right.take_active_load().unwrap().1.folder, local("right"));
    let reopened = left.reopen(now).unwrap();
    assert_ne!(reopened, a);
    assert_eq!(left.take_active_load().unwrap().0, reopened);
}
