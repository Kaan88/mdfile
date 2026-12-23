//! Tree rows in Details with branches in every state. The app tests cover the
//! runtime that produces them.
use super::tests::{Fixture, finish};
use super::*;
use mdfile_core::listing::Snapshot;
use mdshared_ui::{
    gfx::{Gfx, Painter},
    theme::LIGHT,
};
use std::path::PathBuf;

fn branch(path: PathBuf, id: u64, content: Content) -> OpenBranch {
    OpenBranch {
        path,
        key: (id, 1),
        content,
        stale: None,
    }
}

/// `a/` still loading, `b/` failed, `c/{one, two}` listed, `d`, `e`.
fn setup(label: &str) -> (Fixture, RealPaneListing, Details) {
    let root = Fixture::new(label);
    for dir in ["a", "b", "c"] {
        std::fs::create_dir(root.0.join(dir)).unwrap();
    }
    for (file, bytes) in [("c/one", 1024), ("c/two", 2048), ("d", 0), ("e", 0)] {
        std::fs::write(root.0.join(file), vec![0; bytes]).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    d.set_view(View::Tree);
    finish(&mut d, &mut pane, &rx);
    let nested = listed(&root.0.join("c"));
    install(&mut d, &pane, branches(&root, nested));
    (root, pane, d)
}

fn listed(path: &std::path::Path) -> Snapshot {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut pane = mdfile_core::listing::real::real_pane_listing(&Default::default(), move || {
        let _ = tx.send(());
    });
    let folder = crate::navigation::start_folder(path).unwrap();
    pane.navigate(folder.into(), Instant::now());
    let end = Instant::now() + std::time::Duration::from_secs(5);
    while !matches!(pane.phase(), PanePhase::Ready { .. }) {
        assert!(Instant::now() < end);
        let _ = rx.recv_timeout(std::time::Duration::from_millis(20));
        pane.poll(Instant::now());
    }
    pane.listing().unwrap().clone()
}

fn branches(root: &Fixture, nested: Snapshot) -> Vec<OpenBranch> {
    vec![
        branch(root.0.join("a"), 1, Content::Loading),
        branch(root.0.join("b"), 2, Content::Failed("No access.".into())),
        branch(root.0.join("c"), 3, Content::Listed(nested)),
    ]
}

fn install(d: &mut Details, pane: &RealPaneListing, branches: Vec<OpenBranch>) {
    d.install_branches(pane, branches, false);
    paint(d, pane);
}

fn paint(d: &mut Details, pane: &RealPaneListing) {
    d.layout((1280., 800.), pane.row_count());
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.);
    d.draw(&mut p, &LIGHT, Some(pane), true, None);
    assert!(d.record_body_paint(&mut p));
}

fn press(d: &mut Details, pane: &mut RealPaneListing, name: KeyName, mods: Mods) {
    let event = Event::Key(KeyPress {
        name: Some(name),
        text: None,
        mods,
        repeat: false,
    });
    d.route_input(pane, &event, mods, Instant::now());
}

fn names(d: &Details) -> Vec<String> {
    let rows = d.tree_rows_for_test();
    d.selection().iter().map(|i| rows[i].clone()).collect()
}

fn click(d: &mut Details, pane: &mut RealPaneListing, row: usize, mods: Mods) {
    let r = d.rows.rect(d.body, row);
    let (x, y, button) = (r.x + 300., r.cy(), Button::Left);
    for event in [
        Event::Press {
            x,
            y,
            button,
            clicks: 1,
        },
        Event::Release { x, y, button },
    ] {
        d.route_input(pane, &event, mods, Instant::now());
    }
}

const ROWS: [&str; 9] = [
    "0:a+",
    "1:…",
    "0:b+",
    "1:!No access.",
    "0:c+",
    "1:one",
    "1:two",
    "0:d",
    "0:e",
];

#[test]
fn status_rows_are_never_selected_or_stopped_at() {
    let (_root, mut pane, mut d) = setup("tree-status");
    assert_eq!(d.tree_rows_for_test(), ROWS);
    let none = Mods::default();
    let shift = Mods {
        shift: true,
        ..none
    };
    let ctrl = Mods { ctrl: true, ..none };
    let mut seen = vec![];
    for _ in 0..7 {
        press(&mut d, &mut pane, KeyName::Down, none);
        seen.extend(names(&d));
    }
    assert_eq!(
        seen,
        ["0:a+", "0:b+", "0:c+", "1:one", "1:two", "0:d", "0:e"]
    );
    seen.clear();
    for _ in 0..6 {
        press(&mut d, &mut pane, KeyName::Up, none);
        seen.extend(names(&d));
    }
    assert_eq!(seen, ["0:d", "1:two", "1:one", "0:c+", "0:b+", "0:a+"]);
    // Nothing to step into yet.
    press(&mut d, &mut pane, KeyName::Right, none);
    assert_eq!(names(&d), ["0:a+"]);
    press(&mut d, &mut pane, KeyName::End, shift);
    assert_eq!(d.selection().len(), 7);
    press(&mut d, &mut pane, KeyName::Char('a'), ctrl);
    assert_eq!(d.selection().len(), 7);
    assert!(!d.selection().contains(1) && !d.selection().contains(3));
    // A click on one is a click on empty space.
    click(&mut d, &mut pane, 3, none);
    assert!(d.selection().is_empty());
    click(&mut d, &mut pane, 0, none);
    click(&mut d, &mut pane, 4, shift);
    assert_eq!(names(&d), ["0:a+", "0:b+", "0:c+"]);
    // The palette's commands go by the same rule.
    d.invert_selection();
    assert_eq!(names(&d), ["1:one", "1:two", "0:d", "0:e"]);
    d.select_all();
    assert_eq!(d.selection().len(), 7);
    assert!(!d.selection().contains(1) && !d.selection().contains(3));
}

#[test]
fn status_text_counts_entries_and_reports_a_failed_refresh() {
    let (root, mut pane, mut d) = setup("tree-text");
    click(&mut d, &mut pane, 5, Mods::default());
    click(
        &mut d,
        &mut pane,
        6,
        Mods {
            ctrl: true,
            ..Default::default()
        },
    );
    assert_eq!(
        d.status_text(Some(&pane)),
        "5 items (2 more shown inside 3 open folders) · 2 selected · 3 KB"
    );
    let mut next = branches(&root, listed(&root.0.join("c")));
    next[2].key.1 = 2;
    next[2].stale = Some("Busy".into());
    install(&mut d, &pane, next);
    assert_eq!(
        d.status_text(Some(&pane)),
        "c: Busy · Showing previous items · F5 to retry"
    );
    assert_eq!(names(&d), ["1:one", "1:two"]);
}

#[test]
fn a_branch_that_fails_moves_the_cursor_without_choosing_its_folder() {
    let (root, mut pane, mut d) = setup("tree-lost");
    click(&mut d, &mut pane, 6, Mods::default());
    let mut next = branches(&root, listed(&root.0.join("c")));
    next[2].content = Content::Failed("Connection lost.".into());
    next[2].key.1 = 2;
    install(&mut d, &pane, next);
    assert_eq!(d.selection().cursor(), Some(4));
    assert!(d.selection().is_empty());
    assert_eq!(d.activation_row(), None);
}

#[test]
fn rows_above_the_viewport_do_not_move_what_is_in_view() {
    let root = Fixture::new("tree-anchor");
    std::fs::create_dir(root.0.join("a")).unwrap();
    for n in 0..200 {
        std::fs::write(root.0.join(format!("a/in{n:03}")), []).unwrap();
        std::fs::write(root.0.join(format!("row{n:03}")), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    d.set_view(View::Tree);
    finish(&mut d, &mut pane, &rx);
    let loading = || vec![branch(root.0.join("a"), 1, Content::Loading)];
    install(&mut d, &pane, loading());
    d.rows.scroll = 100. * d.rows.row_h + 7.;
    let top = |d: &Details| d.tree_rows_for_test()[d.rows.visible().start].clone();
    let before = top(&d);
    let ready = vec![OpenBranch {
        key: (1, 2),
        ..branch(
            root.0.join("a"),
            1,
            Content::Listed(listed(&root.0.join("a"))),
        )
    }];
    install(&mut d, &pane, ready);
    assert_eq!(top(&d), before);
    assert_eq!(d.rows.scroll % d.rows.row_h, 7.);
    // Unchanged branches install nothing.
    d.tree.painted = true;
    let same = vec![OpenBranch {
        key: (1, 2),
        ..branch(root.0.join("a"), 1, Content::Loading)
    }];
    assert_eq!(d.install_branches(&pane, same, false), Installed::Same);
    assert!(d.tree.painted);
    install(&mut d, &pane, vec![]);
    assert_eq!(top(&d), before);
}

#[test]
fn a_rescan_only_counts_as_moved_when_a_row_moved() {
    let (root, mut pane, mut d) = setup("tree-rescan");
    click(&mut d, &mut pane, 6, Mods::default());
    let c = root.0.join("c");
    let mut revision = 1;
    let mut rescan = |d: &mut Details| {
        d.tree.painted = true;
        revision += 1;
        let mut next = branches(&root, listed(&c));
        next[2].key.1 = revision;
        let installed = d.install_branches(&pane, next, false);
        (installed, d.tree.painted)
    };
    assert_eq!(rescan(&mut d), (Installed::Same, true));
    std::fs::write(c.join("two"), [0; 9]).unwrap();
    assert_eq!(rescan(&mut d), (Installed::Redraw, true));
    assert_eq!(rescan(&mut d), (Installed::Same, true));
    std::fs::rename(c.join("two"), c.join("zwei")).unwrap();
    assert_eq!(rescan(&mut d), (Installed::Moved, false));
    std::fs::remove_file(c.join("zwei")).unwrap();
    std::fs::create_dir(c.join("zwei")).unwrap();
    // Folders sort first.
    assert_eq!(rescan(&mut d), (Installed::Moved, false));
    assert_eq!(d.tree_rows_for_test()[4..7], ["0:c+", "1:zwei", "1:one"]);
}

#[test]
fn only_folders_that_can_open_in_place_have_a_chevron() {
    use mdfile_core::listing::CompactEntry;
    use mdshared_app::dirlist::{Attributes, Kind, ReparseKind};
    let plain = Attributes {
        hidden: false,
        system: false,
        read_only: false,
        offline: false,
        placeholder: false,
        reparse: ReparseKind::None,
    };
    let check = |kind, attributes| {
        super::tree::expandable(&CompactEntry {
            name: "x".as_ref(),
            kind,
            size: 0,
            modified: None,
            created: None,
            attributes,
        })
    };
    assert!(check(Kind::Folder, plain));
    assert!(!check(Kind::File, plain));
    for reparse in [
        ReparseKind::DirectoryLink,
        ReparseKind::Link,
        ReparseKind::Other,
    ] {
        assert!(!check(Kind::Folder, Attributes { reparse, ..plain }));
    }
    for (offline, placeholder) in [(true, false), (false, true)] {
        let attributes = Attributes {
            offline,
            placeholder,
            ..plain
        };
        assert!(!check(Kind::Folder, attributes));
    }
}

#[cfg(feature = "a11y")]
#[test]
fn loading_and_failed_rows_are_readable_and_inert() {
    use mdshared_ui::a11y::{self, accesskit::Role};
    let (_root, pane, d) = setup("tree-status-a11y");
    let root = a11y::id("window");
    let mut tree = a11y::Tree::new(root);
    tree.begin();
    let (group, focus) = d.nodes(&mut tree, Some(&pane));
    tree.add(root, a11y::window("mdfile", 1., vec![group]));
    let update = tree.end(focus);
    let mut labels: Vec<_> = update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == Role::Label)
        .collect();
    labels.sort_by_key(|(_, node)| node.label().map(str::to_owned));
    assert_eq!(
        labels
            .iter()
            .map(|(_, node)| (node.label().unwrap(), node.level()))
            .collect::<Vec<_>>(),
        [("Loading…", Some(1)), ("No access.", Some(1))]
    );
    for (id, _) in labels {
        assert!(!d.accepts(&pane, *id, a11y::accesskit::Action::Click));
    }
}
