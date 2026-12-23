//! Tree through the production router: real folders, real branch workers.
use super::super::palette::type_str;
use super::grid::view_button;
use super::*;
use mdfile_core::{
    listing::{Column, Sort},
    state::TabDescriptor,
};
use std::collections::VecDeque;

/// `alpha/{deep/{leaf.txt}, inner.txt}`, `beta/{notes.txt}`, `child/`, `root.txt`.
fn start(
    label: &str,
) -> (
    Fixture,
    MdfileApp,
    Host,
    mpsc::Receiver<PathBuf>,
    FolderPath,
) {
    let (fixture, mut app, rx, base, drives) = isolated(label);
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    fs::create_dir_all(fixture.0.join("alpha/deep")).unwrap();
    fs::create_dir(fixture.0.join("beta")).unwrap();
    for file in [
        "alpha/deep/leaf.txt",
        "alpha/inner.txt",
        "beta/notes.txt",
        "root.txt",
    ] {
        fs::write(fixture.0.join(file), []).unwrap();
    }
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('3'), true);
    host.paint_rows(&mut app);
    (fixture, app, host, calls, base)
}

/// Visible rows as `depth:name`, `+` for an open folder.
fn rows(app: &MdfileApp) -> Vec<String> {
    app.details.tree_rows_for_test()
}

fn selected(app: &MdfileApp) -> Vec<String> {
    let rows = rows(app);
    app.details
        .selection()
        .iter()
        .map(|i| rows[i].clone())
        .collect()
}

fn cursor(app: &MdfileApp) -> Option<String> {
    app.details
        .selection()
        .cursor()
        .map(|i| rows(app)[i].clone())
}

fn step(host: &mut Host, app: &mut MdfileApp) {
    while let Ok(msg) = host.rx.try_recv() {
        app.route_message(host, msg);
    }
    app.route_message(host, Msg::Listing);
    app.poll_tree(host, None);
    app.schedule_details(host);
}

fn until(host: &mut Host, app: &mut MdfileApp, done: impl Fn(&MdfileApp) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done(app) {
        assert!(Instant::now() < end, "stalled at {:?}", rows(app));
        step(host, app);
        std::thread::yield_now();
    }
    host.paint_rows(app);
}

fn until_rows(host: &mut Host, app: &mut MdfileApp, expected: &[&str]) {
    until(host, app, |app| rows(app) == expected);
}

fn press(host: &mut Host, app: &mut MdfileApp, name: KeyName) {
    host.event(app, key(name, Mods::default()));
}

fn at(app: &MdfileApp, name: &str) -> usize {
    rows(app).iter().position(|row| row == name).unwrap()
}

fn chevron(host: &mut Host, app: &mut MdfileApp, row: usize, clicks: u32) {
    let depth = rows(app)[row].split(':').next().unwrap().parse().unwrap();
    let hit = app.details.tree_row_geometry(row, depth).chevron;
    let (x, y, button) = (hit.cx(), hit.cy(), Button::Left);
    host.event(
        app,
        Event::Press {
            x,
            y,
            button,
            clicks,
        },
    );
    host.event(app, Event::Release { x, y, button });
}

/// Branch wakes share the queue with the open worker.
fn failed_open(host: &mut Host, app: &mut MdfileApp) {
    until(host, app, |app| !app.tabs.file_pending);
    assert!(app.toast.as_deref().unwrap().contains("Could not open"));
}

fn pick(host: &mut Host, app: &mut MdfileApp, name: &str) {
    let row = at(app, name);
    host.click(app, row, 1);
}

fn open(host: &mut Host, app: &mut MdfileApp, name: &str) {
    chevron(host, app, at(app, name), 1);
    host.paint_rows(app);
    until(host, app, |app| {
        !rows(app).iter().any(|row| row.ends_with('…'))
    });
}

const CLOSED: [&str; 4] = ["0:alpha", "0:beta", "0:child", "0:root.txt"];

#[test]
fn third_button_and_shortcut_show_tree_and_save_it_with_the_tab() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-switch");
    let saved = |app: &MdfileApp| match &app.window().active_tab().active_pane().unwrap().descriptor
    {
        TabDescriptor::Folder(tab) => tab.view,
        _ => panic!(),
    };
    assert_eq!((app.details.view(), saved(&app)), (View::Tree, View::Tree));
    assert_eq!(rows(&app), CLOSED);
    for (index, view) in [
        (0, View::Details),
        (2, View::Tree),
        (1, View::Grid),
        (2, View::Tree),
    ] {
        view_button(&mut host, &mut app, index, true);
        view_button(&mut host, &mut app, index, false);
        host.paint_rows(&mut app);
        assert_eq!((app.details.view(), saved(&app)), (view, view));
        assert_eq!(app.tree.runtime().unwrap().is_active(), view == View::Tree);
    }
    // The characters that Shift+3 gives on US, UK and Turkish layouts.
    for c in ['#', '£', '^'] {
        ctrl(&mut host, &mut app, KeyName::Char('1'), true);
        host.paint_rows(&mut app);
        assert_eq!(app.details.view(), View::Details);
        ctrl(&mut host, &mut app, KeyName::Char(c), true);
        host.paint_rows(&mut app);
        assert_eq!(app.details.view(), View::Tree);
    }
    no_launch(app, calls);
}

#[test]
fn chevron_toggles_in_place_without_choosing_or_opening_a_row() {
    let (_fixture, mut app, mut host, calls, base) = start("tree-chevron");
    host.click(&mut app, 3, 1);
    assert_eq!(selected(&app), ["0:root.txt"]);
    chevron(&mut host, &mut app, 0, 1);
    // The second half of a double click closes it again, never travels.
    host.paint_rows(&mut app);
    assert!(rows(&app)[0].ends_with('+'));
    chevron(&mut host, &mut app, 0, 2);
    host.paint_rows(&mut app);
    assert_eq!(rows(&app), CLOSED);
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 0);
    assert_eq!(app.address.base().as_folder(), Some(&base));

    open(&mut host, &mut app, "0:alpha");
    assert_eq!(
        rows(&app),
        [
            "0:alpha+",
            "1:deep",
            "1:inner.txt",
            "0:beta",
            "0:child",
            "0:root.txt"
        ]
    );
    assert_eq!(selected(&app), ["0:root.txt"], "follows its row down");
    open(&mut host, &mut app, "1:deep");
    assert_eq!(rows(&app)[1..3], ["1:deep+", "2:leaf.txt"]);
    let status = app.details.status_text(app.pane.as_ref());
    assert_eq!(
        status,
        "4 items (3 more shown inside 2 open folders) · 1 selected · 0 KB"
    );
    if let Some(path) = std::env::var_os("MDFILE_TREE_LIVE") {
        let mut image = mdshared_text::Bitmap::new(1280, 800);
        let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
        p.fill(Rect::new(0., 0., 1280., 800.), app.pal.page);
        app.draw_content(&mut p, host.size, true, Instant::now());
        image.write_png(&PathBuf::from(path)).unwrap();
    }
    no_launch(app, calls);
}

#[test]
fn presses_wait_for_the_moved_rows_to_be_painted() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-unpainted");
    host.click(&mut app, 3, 1);
    chevron(&mut host, &mut app, 0, 1);
    assert_eq!(rows(&app).len(), 5, "one loading row");
    host.click(&mut app, 1, 1);
    assert_eq!(selected(&app), ["0:root.txt"]);
    // The lost press may have been meant to replace the selection.
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    host.paint_rows(&mut app);
    host.click(&mut app, 2, 1);
    assert_eq!(selected(&app), ["0:beta"]);
    no_launch(app, calls);
}

#[test]
fn right_and_left_open_step_and_close_as_in_explorer() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-keys");
    host.click(&mut app, 0, 1);
    press(&mut host, &mut app, KeyName::Right);
    until(&mut host, &mut app, |app| rows(app).len() == 6);
    assert_eq!(cursor(&app).as_deref(), Some("0:alpha+"));
    press(&mut host, &mut app, KeyName::Right);
    assert_eq!(selected(&app), ["1:deep"]);
    press(&mut host, &mut app, KeyName::Down);
    assert_eq!(selected(&app), ["1:inner.txt"]);
    press(&mut host, &mut app, KeyName::Right);
    assert_eq!(
        selected(&app),
        ["1:inner.txt"],
        "a file has nothing to open"
    );
    press(&mut host, &mut app, KeyName::Left);
    assert_eq!(selected(&app), ["0:alpha+"]);
    press(&mut host, &mut app, KeyName::Left);
    assert_eq!(rows(&app), CLOSED);
    assert_eq!(selected(&app), ["0:alpha"]);
    press(&mut host, &mut app, KeyName::Left);
    assert_eq!(selected(&app), ["0:alpha"]);
    // With modifiers these belong to other commands.
    ctrl(&mut host, &mut app, KeyName::Right, true);
    assert_eq!(rows(&app), CLOSED);
    no_launch(app, calls);
}

#[test]
fn closing_a_folder_selects_it_when_it_held_the_selection() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-close");
    open(&mut host, &mut app, "0:alpha");
    open(&mut host, &mut app, "1:deep");
    pick(&mut host, &mut app, "2:leaf.txt");
    chevron(&mut host, &mut app, 0, 1);
    assert_eq!(selected(&app), ["0:alpha"]);
    host.paint_rows(&mut app);
    // `deep` was not closed itself, so it comes back open.
    open(&mut host, &mut app, "0:alpha");
    until(&mut host, &mut app, |app| {
        rows(app)[..3] == ["0:alpha+", "1:deep+", "2:leaf.txt"]
    });
    assert_eq!(selected(&app), ["0:alpha+"]);
    no_launch(app, calls);
}

#[test]
fn nested_rows_open_their_own_file_and_folder() {
    let (fixture, mut app, mut host, calls, base) = start("tree-activate");
    // The same name at the root must not be opened instead.
    fs::write(fixture.0.join("inner.txt"), []).unwrap();
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 5);
    open(&mut host, &mut app, "0:alpha");
    let file = at(&app, "1:inner.txt");
    host.click(&mut app, file, 1);
    host.click(&mut app, file, 2);
    let expected = fixture.0.join("alpha").join("inner.txt");
    assert_eq!(calls.recv_timeout(STORE_WAIT).unwrap(), expected);
    failed_open(&mut host, &mut app);
    host.event(&mut app, enter());
    assert_eq!(calls.recv_timeout(STORE_WAIT).unwrap(), expected);
    failed_open(&mut host, &mut app);
    let root = at(&app, "0:inner.txt");
    host.click(&mut app, root, 1);
    host.event(&mut app, enter());
    assert_eq!(
        calls.recv_timeout(STORE_WAIT).unwrap(),
        fixture.0.join("inner.txt")
    );
    failed_open(&mut host, &mut app);

    let deep = base.join_segment("alpha").join_segment("deep");
    pick(&mut host, &mut app, "1:deep");
    ctrl(&mut host, &mut app, KeyName::Enter, false);
    let tabs = app.window().tabs();
    assert!(matches!(
        &tabs[1].active_pane().unwrap().descriptor,
        TabDescriptor::Folder(tab) if tab.folder == deep
    ));
    host.event(&mut app, enter());
    app.schedule_details(&mut host);
    assert_eq!(app.address.base().as_folder(), Some(&deep));
    until(&mut host, &mut app, |app| rows(app) == ["0:leaf.txt"]);
    assert_eq!(app.details.view(), View::Tree);
    no_launch(app, calls);
}

#[test]
fn a_file_that_left_its_open_folder_is_not_activated() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-stale-file");
    open(&mut host, &mut app, "0:alpha");
    pick(&mut host, &mut app, "1:inner.txt");
    let intent = input(&mut app, enter()).unwrap();
    press(&mut host, &mut app, KeyName::Left);
    press(&mut host, &mut app, KeyName::Left);
    assert_eq!(rows(&app), CLOSED);
    app.activate_file(intent, true, host.sender()).unwrap();
    assert!(!app.tabs.file_pending);
    no_launch(app, calls);
}

#[test]
fn typing_jumps_into_open_folders() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-jump");
    open(&mut host, &mut app, "0:alpha");
    open(&mut host, &mut app, "1:deep");
    host.event(&mut app, Event::Text("le".into()));
    until(&mut host, &mut app, |app| selected(app) == ["2:leaf.txt"]);
    no_launch(app, calls);
}

#[test]
fn sorting_applies_inside_each_folder() {
    let (fixture, mut app, mut host, calls, _) = start("tree-sort");
    for (name, bytes) in [("alpha/a", 3), ("alpha/b", 9), ("x", 1), ("y", 5)] {
        fs::write(fixture.0.join(name), vec![0; bytes * 1024]).unwrap();
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 6);
    open(&mut host, &mut app, "0:alpha");
    pick(&mut host, &mut app, "1:a");
    app.pane.as_mut().unwrap().set_sort(
        Sort {
            column: Column::Size,
            descending: true,
        },
        Instant::now(),
    );
    until_rows(
        &mut host,
        &mut app,
        &[
            "0:alpha+",
            "1:deep",
            "1:b",
            "1:a",
            "1:inner.txt",
            "0:beta",
            "0:child",
            "0:y",
            "0:x",
            "0:root.txt",
        ],
    );
    assert_eq!(selected(&app), ["1:a"]);
    no_launch(app, calls);
}

#[test]
fn refresh_reads_open_folders_and_drops_the_ones_that_left() {
    let (fixture, mut app, mut host, calls, base) = start("tree-refresh");
    open(&mut host, &mut app, "0:alpha");
    open(&mut host, &mut app, "1:deep");
    pick(&mut host, &mut app, "1:inner.txt");
    fs::write(fixture.0.join("alpha/early.txt"), []).unwrap();
    fs::remove_dir_all(fixture.0.join("alpha/deep")).unwrap();
    press(&mut host, &mut app, KeyName::F(5));
    until_rows(
        &mut host,
        &mut app,
        &[
            "0:alpha+",
            "1:early.txt",
            "1:inner.txt",
            "0:beta",
            "0:child",
            "0:root.txt",
        ],
    );
    assert_eq!(selected(&app), ["1:inner.txt"]);
    // A new folder with the old name starts closed.
    assert_eq!(app.tree.remembered(&base), [fixture.0.join("alpha")]);
    fs::create_dir(fixture.0.join("alpha/deep")).unwrap();
    press(&mut host, &mut app, KeyName::F(5));
    until(&mut host, &mut app, |app| {
        rows(app).contains(&"1:deep".into())
    });
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 1);
    no_launch(app, calls);
}

#[test]
fn open_folders_and_nested_selection_return_with_back_and_with_the_view() {
    let (_fixture, mut app, mut host, calls, base) = start("tree-back");
    open(&mut host, &mut app, "0:alpha");
    open(&mut host, &mut app, "1:deep");
    let all = rows(&app);
    pick(&mut host, &mut app, "2:leaf.txt");
    app.navigate(&mut host, folder(base.join_segment("beta")));
    assert!(
        !app.tree.runtime().unwrap().is_active(),
        "branches cancelled"
    );
    // Until the new folder answers, the old rows stay as they were, inert.
    assert!(app.pane.as_ref().unwrap().is_showing_previous());
    assert_eq!(rows(&app), all);
    press(&mut host, &mut app, KeyName::Left);
    assert_eq!(rows(&app), all);
    until_rows(&mut host, &mut app, &["0:notes.txt"]);
    app.control(&mut host, Control::Back);
    until(&mut host, &mut app, |app| rows(app) == all);
    assert_eq!(selected(&app), ["2:leaf.txt"]);
    assert_eq!(cursor(&app).as_deref(), Some("2:leaf.txt"));

    // Details has no nested rows. The cursor stays with the folder, but Enter
    // must not open it: nobody chose it.
    ctrl(&mut host, &mut app, KeyName::Char('1'), true);
    host.paint_rows(&mut app);
    assert_eq!(app.details.selection().cursor(), Some(0));
    assert_eq!(app.details.activation_row(), None);
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 0);
    ctrl(&mut host, &mut app, KeyName::Char('3'), true);
    until(&mut host, &mut app, |app| rows(app) == all);
    no_launch(app, calls);
}

#[test]
fn scroll_inside_an_open_folder_returns_unless_the_user_scrolls_first() {
    let (fixture, mut app, mut host, calls, base) = start("tree-scroll");
    for n in 0..200 {
        fs::write(fixture.0.join(format!("alpha/in{n:03}")), []).unwrap();
        fs::write(fixture.0.join(format!("row{n:03}")), []).unwrap();
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 204);
    open(&mut host, &mut app, "0:alpha");
    let wheel = |host: &mut Host, app: &mut MdfileApp, dy| {
        host.event(app, Event::PointerMove { x: 530., y: 300. });
        host.event(
            app,
            Event::Wheel {
                dx: 0.,
                dy,
                precise: true,
            },
        );
    };
    let top = |app: &MdfileApp| rows(app)[app.details.top_row_for_test()].clone();
    wheel(&mut host, &mut app, -(28. * 100. + 9.));
    let (row, offset) = (top(&app), app.details.scroll_for_test());
    assert!(row.starts_with("1:in"), "{row}");
    for scroll_first in [false, true] {
        app.navigate(&mut host, folder(base.join_segment("beta")));
        until_rows(&mut host, &mut app, &["0:notes.txt"]);
        app.control(&mut host, Control::Back);
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        if scroll_first {
            wheel(&mut host, &mut app, 28. * 1000.);
        }
        until(&mut host, &mut app, |app| rows(app).len() == 406);
        if scroll_first {
            assert_eq!(app.details.scroll_for_test(), 0.);
        } else {
            assert_eq!(
                (top(&app), app.details.scroll_for_test()),
                (row.clone(), offset)
            );
        }
    }
    no_launch(app, calls);
}

#[test]
fn newer_row_input_wins_over_a_nested_bookmark() {
    let (_fixture, mut app, mut host, calls, base) = start("tree-back-input");
    open(&mut host, &mut app, "0:alpha");
    pick(&mut host, &mut app, "1:inner.txt");
    app.navigate(&mut host, folder(base.join_segment("beta")));
    until_rows(&mut host, &mut app, &["0:notes.txt"]);
    app.control(&mut host, Control::Back);
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    press(&mut host, &mut app, KeyName::End);
    assert_eq!(selected(&app), ["0:root.txt"]);
    until(&mut host, &mut app, |app| rows(app).len() == 6);
    assert_eq!(selected(&app), ["0:root.txt"]);
    no_launch(app, calls);
}

#[test]
fn leaving_again_before_folders_load_keeps_the_nested_row_and_its_cursor() {
    let (fixture, mut app, mut host, calls, base) = start("tree-twice");
    open(&mut host, &mut app, "0:alpha");
    let all = rows(&app);
    let file = fixture.0.join("alpha").join("inner.txt");
    for how in ["tab", "evicted tab", "back"] {
        pick(&mut host, &mut app, "1:inner.txt");
        for _ in 0..3 {
            if how == "back" {
                app.navigate(&mut host, folder(base.join_segment("beta")));
                until_rows(&mut host, &mut app, &["0:notes.txt"]);
                app.control(&mut host, Control::Back);
                host.drain_until(&mut app, ready);
            } else {
                ctrl(&mut host, &mut app, KeyName::Char('t'), false);
                assert!(app.home());
                if how == "evicted tab" {
                    let deadline = app.window().next_eviction().unwrap();
                    app.sync_tabs(&mut host, deadline, false);
                }
                ctrl(&mut host, &mut app, KeyName::Char('w'), false);
            }
        }
        until(&mut host, &mut app, |app| ready(app) && rows(app) == all);
        assert_eq!(selected(&app), ["1:inner.txt"], "{how}");
        assert_eq!(cursor(&app).as_deref(), Some("1:inner.txt"), "{how}");
        host.event(&mut app, enter());
        assert_eq!(calls.recv_timeout(STORE_WAIT).unwrap(), file, "{how}");
        failed_open(&mut host, &mut app);
    }
    no_launch(app, calls);
}

#[test]
fn a_rescan_that_moves_no_row_does_not_hold_up_input() {
    let (fixture, mut app, mut host, calls, _) = start("tree-rescan");
    open(&mut host, &mut app, "0:alpha");
    pick(&mut host, &mut app, "1:inner.txt");
    fs::write(fixture.0.join("alpha/inner.txt"), vec![0; 5 << 10]).unwrap();
    app.tree.refresh(app.pane.as_ref().unwrap(), Instant::now());
    let end = Instant::now() + Duration::from_secs(5);
    while !app.details.status_text(app.pane.as_ref()).contains("5 KB") {
        assert!(Instant::now() < end);
        step(&mut host, &mut app);
        std::thread::yield_now();
    }
    // Not painted since.
    assert!(!app.details_disarmed);
    press(&mut host, &mut app, KeyName::Down);
    assert_eq!(selected(&app), ["0:beta"]);
    let inner = at(&app, "1:inner.txt");
    host.click(&mut app, inner, 1);
    assert_eq!(selected(&app), ["1:inner.txt"]);
    no_launch(app, calls);
}

#[test]
fn hidden_and_evicted_tabs_hold_no_branches_and_come_back_as_they_were() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-tabs");
    open(&mut host, &mut app, "0:alpha");
    open(&mut host, &mut app, "1:deep");
    let all = rows(&app);
    pick(&mut host, &mut app, "2:leaf.txt");
    for evict in [false, true] {
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        assert!(app.home());
        assert!(!app.tree.runtime().unwrap().is_active());
        assert!(!app.tabs.has_hidden_tree());
        // A late wake for the cancelled branches changes nothing.
        step_home(&mut host, &mut app);
        if evict {
            let deadline = app.window().next_eviction().unwrap();
            app.sync_tabs(&mut host, deadline, false);
            assert!(!app.window().tabs()[0].is_resident());
        }
        ctrl(&mut host, &mut app, KeyName::Char('w'), false);
        until(&mut host, &mut app, |app| ready(app) && rows(app) == all);
        assert_eq!(selected(&app), ["2:leaf.txt"], "evicted: {evict}");
    }
    // A duplicate has only the saved names.
    let id = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::Duplicate(id));
    until(&mut host, &mut app, |app| ready(app) && rows(app) == all);
    assert_eq!(selected(&app), ["2:leaf.txt"]);
    no_launch(app, calls);
}

fn step_home(host: &mut Host, app: &mut MdfileApp) {
    while let Ok(msg) = host.rx.try_recv() {
        app.route_message(host, msg);
    }
    app.poll_tree(host, None);
}

#[test]
fn large_selection_moves_on_the_worker_and_stays_with_its_files() {
    let (fixture, mut app, mut host, calls, base) = start("tree-large");
    for n in 0..600 {
        fs::write(fixture.0.join(format!("row{n:03}")), []).unwrap();
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 604);
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    chevron(&mut host, &mut app, 0, 1);
    until(&mut host, &mut app, |app| {
        rows(app).len() == 606 && !app.details.blocks_listing()
    });
    assert_eq!(app.details.selection().len(), 604);
    assert!(!selected(&app).iter().any(|row| row.starts_with('1')));
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    assert_eq!(app.details.selection().len(), 606);
    // Back restores the folder's own rows from the packed bookmark.
    app.navigate(&mut host, folder(base.join_segment("beta")));
    until_rows(&mut host, &mut app, &["0:notes.txt"]);
    app.control(&mut host, Control::Back);
    until(&mut host, &mut app, |app| {
        rows(app).len() == 606 && !app.details.blocks_listing()
    });
    assert_eq!(app.details.selection().len(), 604);
    ctrl(&mut host, &mut app, KeyName::Char('1'), true);
    until_settled(&mut host, &mut app);
    assert_eq!(app.details.selection().len(), 604);
    no_launch(app, calls);
}

fn until_settled(host: &mut Host, app: &mut MdfileApp) {
    let end = Instant::now() + Duration::from_secs(5);
    while app.details.blocks_listing() {
        assert!(Instant::now() < end);
        step(host, app);
        std::thread::yield_now();
    }
}

#[test]
fn the_open_folder_limit_is_explained() {
    let (fixture, mut app, mut host, calls, base) = start("tree-limit");
    for n in 0..30 {
        fs::create_dir(fixture.0.join(format!("a{n:02}"))).unwrap();
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 34);
    press(&mut host, &mut app, KeyName::Home);
    for n in 0..25 {
        assert_eq!(app.toast, None, "after {n}");
        press(&mut host, &mut app, KeyName::Right);
        host.paint_rows(&mut app);
        until(&mut host, &mut app, |app| {
            !rows(app).iter().any(|row| row.ends_with('…'))
        });
        press(&mut host, &mut app, KeyName::Down);
    }
    assert_eq!(
        app.toast.as_deref(),
        Some("24 folders are already open here · Close one first")
    );
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 24);
    assert_eq!(app.tree.remembered(&base).len(), 24);
    no_launch(app, calls);
}

#[test]
fn remembered_folders_beyond_the_limit_stay_closed_and_say_so_once() {
    let (fixture, mut app, mut host, calls, base) = start("tree-remember-limit");
    for n in 0..20 {
        fs::create_dir_all(fixture.0.join(format!("alpha/in{n:02}"))).unwrap();
        fs::create_dir(fixture.0.join(format!("b{n:02}"))).unwrap();
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 24);
    open(&mut host, &mut app, "0:alpha");
    for n in 0..20 {
        open(&mut host, &mut app, &format!("1:in{n:02}"));
    }
    // Closing `alpha` keeps its folders in mind and makes room for others.
    chevron(&mut host, &mut app, 0, 1);
    host.paint_rows(&mut app);
    for n in 0..20 {
        open(&mut host, &mut app, &format!("0:b{n:02}"));
    }
    assert_eq!(
        (app.toast.take(), app.tree.remembered(&base).len()),
        (None, 40)
    );
    chevron(&mut host, &mut app, 0, 1);
    until(&mut host, &mut app, |app| {
        app.tree.runtime().unwrap().branch_count() == 24
            && !rows(app).iter().any(|row| row.ends_with('…'))
    });
    let notice = "Some folders stayed closed · Tree view keeps up to 24 open";
    assert_eq!(app.toast.take().as_deref(), Some(notice));
    assert_eq!(app.tree.remembered(&base).len(), 24);
    // Room for one more: nothing opens by itself, and nothing is said again.
    let row = at(&app, "1:in00+");
    chevron(&mut host, &mut app, row, 1);
    for _ in 0..20 {
        step(&mut host, &mut app);
    }
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 23);
    assert_eq!(app.toast, None);
    no_launch(app, calls);
}

#[test]
fn the_remembered_set_of_one_folder_is_bounded() {
    let (fixture, mut app, mut host, calls, base) = start("tree-remember-cap");
    // Few enough rows at a time to click on each.
    for n in 0..108 {
        fs::create_dir_all(fixture.0.join(format!("a{:02}/in{n:03}", n / 9))).unwrap();
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 16);
    for group in 0..12 {
        open(&mut host, &mut app, &format!("0:a{group:02}"));
        for n in group * 9..group * 9 + 9 {
            open(&mut host, &mut app, &format!("1:in{n:03}"));
        }
        assert_eq!(app.tree.runtime().unwrap().branch_count(), 10);
        let row = at(&app, &format!("0:a{group:02}+"));
        chevron(&mut host, &mut app, row, 1);
        host.paint_rows(&mut app);
    }
    let remembered = app.tree.remembered(&base);
    assert_eq!(remembered.len(), 95, "96 and then `a11` was closed");
    // The ones opened longest ago went first.
    assert!(!remembered.contains(&fixture.0.join("a01/in012")));
    assert!(remembered.contains(&fixture.0.join("a01/in013")));
    assert!(remembered.contains(&fixture.0.join("a11/in107")));
    no_launch(app, calls);
}

#[test]
fn a_top_row_of_the_folder_itself_returns_below_open_folders() {
    let (fixture, mut app, mut host, calls, base) = start("tree-scroll-root");
    fs::remove_file(fixture.0.join("beta/notes.txt")).unwrap();
    for n in 0..200 {
        fs::write(fixture.0.join(format!("beta/in{n:03}")), []).unwrap();
    }
    fs::write(fixture.0.join("zz.txt"), []).unwrap();
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 5);
    open(&mut host, &mut app, "0:beta");
    // `beta` on top, its 200 files below it. Without them nothing scrolls.
    let wheel = |host: &mut Host, app: &mut MdfileApp, dy| {
        host.event(app, Event::PointerMove { x: 530., y: 300. });
        host.event(
            app,
            Event::Wheel {
                dx: 0.,
                dy,
                precise: true,
            },
        );
    };
    let top = |app: &MdfileApp| rows(app)[app.details.top_row_for_test()].clone();
    wheel(&mut host, &mut app, -(28. + 9.));
    let (row, offset) = (top(&app), app.details.scroll_for_test());
    assert_eq!(row, "0:beta+");
    for how in ["back", "back at once", "tab", "evicted tab"] {
        if how.starts_with("back") {
            app.navigate(&mut host, folder(base.join_segment("alpha")));
            until_rows(&mut host, &mut app, &["0:deep", "0:inner.txt"]);
            app.control(&mut host, Control::Back);
        } else {
            ctrl(&mut host, &mut app, KeyName::Char('t'), false);
            step_home(&mut host, &mut app);
            if how == "evicted tab" {
                let deadline = app.window().next_eviction().unwrap();
                app.sync_tabs(&mut host, deadline, false);
            }
            ctrl(&mut host, &mut app, KeyName::Char('w'), false);
        }
        if how == "back at once" {
            // Leaves again before `beta` has loaded.
            host.drain_until(&mut app, ready);
            app.navigate(&mut host, folder(base.join_segment("alpha")));
            until_rows(&mut host, &mut app, &["0:deep", "0:inner.txt"]);
            app.control(&mut host, Control::Back);
        }
        until(&mut host, &mut app, |app| {
            ready(app) && rows(app).len() == 205
        });
        assert_eq!(
            (top(&app), app.details.scroll_for_test()),
            (row.clone(), offset),
            "{how}"
        );
        step(&mut host, &mut app);
        assert_eq!(app.details.scroll_for_test(), offset);
    }
    no_launch(app, calls);
}

/// A symlink, or on Windows a junction, which needs no privilege.
fn link_folder(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link).is_ok();
    #[cfg(windows)]
    return std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, target])
        .output()
        .is_ok_and(|out| out.status.success());
}

#[test]
fn links_are_refused_without_a_read() {
    let (fixture, mut app, mut host, calls, base) = start("tree-link");
    if !link_folder(&fixture.0.join("alpha"), &fixture.0.join("a-link")) {
        println!("skipping: cannot create a folder link here");
        return;
    }
    app.control(&mut host, Control::Refresh);
    until(&mut host, &mut app, |app| rows(app).len() == 5);
    let row = at(&app, "0:a-link");
    host.click(&mut app, row, 1);
    press(&mut host, &mut app, KeyName::Right);
    // Unix does not say what a link points at, so only Windows gets a reason.
    assert_eq!(
        app.toast.as_deref(),
        cfg!(windows).then_some("Links are not opened in place in Tree view")
    );
    chevron(&mut host, &mut app, row, 1);
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 0);
    assert!(app.tree.remembered(&base).is_empty());
    no_launch(app, calls);
}

/// The headless runtime tests cover the same change on Windows.
#[cfg(unix)]
#[test]
fn an_open_folder_replaced_by_a_link_is_dropped() {
    let (fixture, mut app, mut host, calls, base) = start("tree-swap");
    open(&mut host, &mut app, "0:alpha");
    fs::rename(fixture.0.join("alpha"), fixture.0.join("moved")).unwrap();
    assert!(link_folder(
        &fixture.0.join("moved"),
        &fixture.0.join("alpha")
    ));
    press(&mut host, &mut app, KeyName::F(5));
    until(&mut host, &mut app, |app| {
        rows(app).contains(&"0:moved".into())
    });
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 0);
    assert!(app.tree.remembered(&base).is_empty());
    no_launch(app, calls);
}

#[test]
fn retired_drive_drops_branches_and_what_was_open() {
    let (_fixture, mut app, mut host, calls, base) = start("tree-retire");
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        println!("skipping: no drive letter to retire");
        return;
    };
    open(&mut host, &mut app, "0:alpha");
    let update = mdfile_core::sidebar::DriveUpdate::disconnected(letter).unwrap();
    app.retire_drives(&update, Instant::now());
    assert!(!app.tree.runtime().unwrap().is_active());
    assert!(app.tree.remembered(&base).is_empty());
    step(&mut host, &mut app);
    assert_eq!(app.tree.runtime().unwrap().branch_count(), 0);
    no_launch(app, calls);
}

/// Needs a drive letter to classify, so it only does anything on Windows.
#[test]
fn share_folders_wait_for_a_permit_and_respect_quarantine() {
    use mdfile_core::{
        location::PathRoot,
        net::{MappedDriveTable, OpKind, ServerKey},
    };
    let (_fixture, mut app, mut host, calls, base) = start("tree-share");
    let PathRoot::Drive(letter) = *base.root() else {
        println!("skipping: no drive letter to classify as a share");
        return;
    };
    let drives = MappedDriveTable::new();
    drives.set_mapped_unc(letter, "Test-NAS");
    // Before the first branch, so the Tree runtime is built on this network.
    app.tree = Default::default();
    app.state.process.caches.net = NetServices::with_classifier(Arc::new(drives));
    let net = app.state.process.caches.net.clone();
    let server = ServerKey::unc("test-nas");
    let held: Vec<_> = (0..net.config().max_ops_per_server)
        .map(|_| {
            net.acquire(&base.clone().into(), OpKind::FolderRead, Instant::now())
                .unwrap()
        })
        .collect();
    chevron(&mut host, &mut app, 0, 1);
    host.paint_rows(&mut app);
    for _ in 0..20 {
        step(&mut host, &mut app);
    }
    assert_eq!(rows(&app)[..2], ["0:alpha+", "1:…"]);
    // The rest of the window works meanwhile.
    pick(&mut host, &mut app, "0:beta");
    assert_eq!(selected(&app), ["0:beta"]);
    drop(held);
    until(&mut host, &mut app, |app| rows(app)[2] == "1:inner.txt");

    net.reachability()
        .record_timeout_server(&server, Instant::now());
    press(&mut host, &mut app, KeyName::Right);
    let row = at(&app, "0:beta+");
    assert!(rows(&app)[row + 1].starts_with("1:!"), "{:?}", rows(&app));
    no_launch(app, calls);
}

/// Every folder is on one share, so share rules also run off Windows.
struct OneShare;

impl mdfile_core::net::DriveClassifier for OneShare {
    fn classify_drive(&self, _: char) -> mdfile_core::net::DriveRemote {
        mdfile_core::net::DriveRemote::MappedUnc {
            server: "test-nas".into(),
        }
    }

    fn server_key_for_folder(&self, _: &FolderPath) -> Option<mdfile_core::net::ServerKey> {
        Some(mdfile_core::net::ServerKey::unc("test-nas"))
    }
}

#[test]
fn a_tab_shown_while_its_share_is_down_keeps_the_nested_row() {
    let (_fixture, mut app, mut host, calls, _) = start("tree-down");
    app.tree = Default::default();
    app.state.process.caches.net = NetServices::with_classifier(Arc::new(OneShare));
    let net = app.state.process.caches.net.clone();
    let server = mdfile_core::net::ServerKey::unc("test-nas");
    // An evicted tab comes back with a pane on this network.
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    ctrl(&mut host, &mut app, KeyName::Char('w'), false);
    until_rows(&mut host, &mut app, &CLOSED);
    assert!(app.pane.as_ref().unwrap().is_remote());
    open(&mut host, &mut app, "0:alpha");
    let all = rows(&app);

    let hide = |host: &mut Host, app: &mut MdfileApp| {
        ctrl(host, app, KeyName::Char('t'), false);
        assert!(app.home());
    };
    let show = |host: &mut Host, app: &mut MdfileApp| {
        ctrl(host, app, KeyName::Char('w'), false);
    };
    let down = || {
        net.reachability()
            .record_timeout_server(&server, Instant::now());
    };
    let lost = |app: &MdfileApp| {
        let phase = app.pane.as_ref().unwrap().phase();
        matches!(phase, PanePhase::Disconnected { .. })
    };
    let wait = |host: &mut Host, app: &mut MdfileApp, done: &dyn Fn(&MdfileApp) -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !done(app) {
            assert!(Instant::now() < end, "stalled at {:?}", rows(app));
            step(host, app);
            std::thread::yield_now();
        }
    };
    let mut cases = VecDeque::from(["folder down", "all down", "shown again while down"]);
    let mut taken_along = 0;
    while let Some(how) = cases.pop_front() {
        // A watch that is still being set up asks the server again when the tab is
        // hidden and shown, and then the outage takes the pane along.
        wait(&mut host, &mut app, &|app| {
            let pane = app.pane.as_ref().unwrap();
            pane.is_watching() && pane.active_read_id().is_none()
        });
        host.paint_rows(&mut app);
        pick(&mut host, &mut app, "1:inner.txt");
        hide(&mut host, &mut app);
        if how == "folder down" {
            show(&mut host, &mut app);
            wait(&mut host, &mut app, &ready);
            app.stop_tree(&mut host);
            down();
            wait(&mut host, &mut app, &|app| {
                rows(app)[1].starts_with("1:!") || lost(app)
            });
            if lost(&app) {
                // A change in the folder can still have the pane ask once more. The
                // row must survive that too, but it is not this case, so take that
                // again.
                taken_along += 1;
                assert!(taken_along < 20, "the pane never stayed");
                cases.push_front(how);
            }
        } else {
            down();
            show(&mut host, &mut app);
            wait(&mut host, &mut app, &lost);
        }
        if how == "shown again while down" {
            hide(&mut host, &mut app);
            show(&mut host, &mut app);
            step(&mut host, &mut app);
            // Nothing can be opened, so no folder waits either.
            assert!(lost(&app));
            assert_eq!(rows(&app), CLOSED);
        }
        assert_ne!(rows(&app), all, "{how}");
        step(&mut host, &mut app);
        net.reachability().clear_server(&server);
        press(&mut host, &mut app, KeyName::F(5));
        until(&mut host, &mut app, |app| ready(app) && rows(app) == all);
        assert_eq!(selected(&app), ["1:inner.txt"], "{how}");
        assert_eq!(cursor(&app).as_deref(), Some("1:inner.txt"), "{how}");
    }
    no_launch(app, calls);
}

#[test]
fn restored_session_tab_opens_as_a_live_tree() {
    let (fixture, mut app, _, base, _) = isolated("tree-session");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    fs::write(fixture.0.join("child/inside.txt"), []).unwrap();
    let mut store = open_store(&fixture);
    let tab = TabDescriptor::Folder(Tab {
        folder: base,
        view: View::Tree,
        sort: Sort::DEFAULT,
    });
    store.set_tabs(std::slice::from_ref(&tab), 0).unwrap();
    store.shutdown(STORE_WAIT).unwrap();
    *app.session.test_store() = Some(open_store(&fixture));
    app.pane = None;
    app.start_visit(&mut host);
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    open(&mut host, &mut app, "0:child");
    assert_eq!(rows(&app)[1], "1:inside.txt");
    let store = app.session.test_store().take().unwrap();
    assert_eq!(store.session().tabs(), [tab]);
    store.shutdown(STORE_WAIT).unwrap();
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn accessibility_items_carry_level_and_state_and_can_be_expanded() {
    use accesskit::{Action, ActionRequest, NodeId, Role, TreeId};
    let (_fixture, mut app, mut host, calls, _) = start("tree-a11y");
    host.click(&mut app, 3, 1);
    fn items(app: &MdfileApp) -> Vec<(NodeId, String, Option<usize>, Option<bool>)> {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        tree.begin();
        let focus = app.build_nodes(&mut tree, "Files", 1.);
        let update = tree.end(focus);
        assert!(update.nodes.iter().any(|(_, n)| n.role() == Role::Tree));
        update
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::TreeItem)
            .map(|(id, n)| (*id, n.label().unwrap().into(), n.level(), n.is_expanded()))
            .collect()
    }
    let send = |host: &mut Host, app: &mut MdfileApp, target_node, action| {
        host.tree = Host::frame(app);
        host.event(
            app,
            Event::Action(ActionRequest {
                action,
                target_node,
                target_tree: TreeId::ROOT,
                data: None,
            }),
        );
    };
    let find =
        |app: &MdfileApp, name: &str| items(app).into_iter().find(|item| item.1 == name).unwrap();
    let alpha = find(&app, "alpha");
    assert_eq!((alpha.2, alpha.3), (Some(0), Some(false)));
    assert_eq!(find(&app, "root.txt").3, None);
    send(&mut host, &mut app, alpha.0, Action::Collapse);
    assert_eq!(rows(&app), CLOSED, "already closed");
    send(&mut host, &mut app, alpha.0, Action::Expand);
    until(&mut host, &mut app, |app| rows(app).len() == 6);
    assert_eq!(selected(&app), ["0:root.txt"], "expanding chooses nothing");
    assert_eq!(find(&app, "alpha").3, Some(true));
    let inner = find(&app, "inner.txt");
    assert_eq!((inner.2, inner.3), (Some(1), None));
    send(&mut host, &mut app, inner.0, Action::Expand);
    assert_eq!(rows(&app).len(), 6);
    send(&mut host, &mut app, inner.0, Action::Click);
    assert_eq!(selected(&app), ["1:inner.txt"]);
    send(&mut host, &mut app, alpha.0, Action::Collapse);
    host.paint_rows(&mut app);
    assert_eq!(rows(&app), CLOSED);
    // The served node of a row that left cannot act.
    send(&mut host, &mut app, inner.0, Action::Click);
    assert_eq!(selected(&app), ["0:alpha"]);
    no_launch(app, calls);
}

#[test]
fn the_palette_offers_tree_and_works_on_its_rows() {
    let (_fixture, mut app, mut host, _calls, _) = start("tree-palette");
    let run = |app: &mut MdfileApp, host: &mut Host, words: &str| {
        press(host, app, KeyName::F(1));
        type_str(app, host, words);
        press(host, app, KeyName::Enter);
        assert!(!app.commands.is_open(), "{words}");
        host.paint_rows(app);
    };
    run(&mut app, &mut host, "details view");
    assert_eq!(app.details.view(), View::Details);
    run(&mut app, &mut host, "tree view");
    assert_eq!(app.details.view(), View::Tree);
    open(&mut host, &mut app, "0:alpha");
    run(&mut app, &mut host, "select all");
    assert_eq!(selected(&app), rows(&app));
    // Already there: listed, but Enter does nothing.
    press(&mut host, &mut app, KeyName::F(1));
    type_str(&mut app, &mut host, "tree view");
    press(&mut host, &mut app, KeyName::Enter);
    assert!(app.commands.is_open());
}

#[test]
fn what_lies_in_a_selected_folder_is_not_copied_a_second_time() {
    let (fixture, mut app, mut host, calls, _) = start("tree-copy");
    chevron(&mut host, &mut app, 0, 1);
    until_rows(
        &mut host,
        &mut app,
        &[
            "0:alpha+",
            "1:deep",
            "1:inner.txt",
            "0:beta",
            "0:child",
            "0:root.txt",
        ],
    );
    let copied = |app: &MdfileApp| {
        app.details
            .selected_paths(app.pane.as_ref().unwrap())
            .unwrap()()
    };
    let at = |path: &str| fixture.0.join(path);
    app.details.select_all();
    assert_eq!(
        copied(&app),
        [at("alpha"), at("beta"), at("child"), at("root.txt")]
    );
    host.click(&mut app, 2, 1);
    assert_eq!(copied(&app), [at("alpha/inner.txt")]);
    no_launch(app, calls);
}
