//! Two panes in one tab, through the real router, painter and folders.
use super::palette::paint_all;
use super::*;
use crate::app::palette_ui::CommandId as Id;
use crate::app::split::Part;
use crate::app::tabs::TabCommand;
use mdfile_core::state::TabDescriptor;
use mdfile_core::{clipboard::Effect, sidebar::DriveUpdate};

fn chord(id: Id) -> Event {
    let chord = mdshared_ui::keys::parse(id.shortcut()).unwrap();
    key(chord.key, chord.mods)
}

/// `left/{one, two, three}`, `right/{four, five}`.
fn start(
    label: &str,
) -> (
    Fixture,
    MdfileApp,
    Host,
    FolderPath,
    mpsc::Receiver<PathBuf>,
) {
    let (fixture, mut app, rx, base, drives) = isolated(label);
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    for (folder, files) in [
        ("left", &["one", "two", "three"][..]),
        ("right", &["four", "five"]),
    ] {
        fs::create_dir(fixture.0.join(folder)).unwrap();
        for file in files {
            fs::write(fixture.0.join(folder).join(file), []).unwrap();
        }
    }
    app.begin_navigation(folder(base.join_segment("left")), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint_all(&mut app, &mut host);
    (fixture, app, host, base, calls)
}

fn ready(app: &MdfileApp) -> bool {
    app.pane.as_ref().is_none_or(|p| {
        matches!(p.phase(), PanePhase::Ready { .. })
            && !p.view_pending()
            && !p.is_showing_previous()
    })
}

/// Until both panes have their rows on screen.
fn settle(app: &mut MdfileApp, host: &mut Host) {
    let end = Instant::now() + Duration::from_secs(5);
    while !ready(app) || app.on_other(|app| !ready(app)) == Some(true) {
        assert!(Instant::now() < end, "stalled");
        while let Ok(msg) = host.rx.try_recv() {
            app.route_message(host, msg);
        }
        app.route_message(host, Msg::Listing);
        app.schedule_details(host);
        app.on_other(|app| {
            app.poll_listing(host);
            app.schedule_details(host);
        });
        std::thread::yield_now();
    }
    paint_all(app, host);
}

/// Splits, and sends the new pane to `right`.
fn split(app: &mut MdfileApp, host: &mut Host, base: &FolderPath) {
    host.event(app, chord(Id::Split));
    settle(app, host);
    app.navigate(host, folder(base.join_segment("right")));
    settle(app, host);
}

fn names(app: &MdfileApp) -> Vec<String> {
    let pane = app.pane.as_ref().unwrap();
    pane.visible_entries()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

fn leaf(app: &MdfileApp) -> String {
    let base = app.address.base().as_folder();
    base.filter(|_| !app.home())
        .and_then(|f| f.leaf_name())
        .unwrap_or("Home")
        .into()
}

/// The folders from left to right, and which one has the focus.
fn shown(app: &mut MdfileApp) -> (Vec<String>, usize) {
    let side = app.window().active_tab().active_pane;
    let mut leaves = vec![leaf(app)];
    if let Some(other) = app.on_other(|app| leaf(app)) {
        leaves.insert(if side == 0 { 1 } else { 0 }, other);
    }
    (leaves, side)
}

fn at(app: &MdfileApp, row: usize) -> (f32, f32) {
    let body = app.details.pane_rect((1280., 800.));
    (body.x + 100., body.y + 28. + 14. + 28. * row as f32 + 4.)
}

fn press(app: &mut MdfileApp, host: &mut Host, (x, y): (f32, f32), clicks: u32) {
    let button = Button::Left;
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

fn selected(app: &MdfileApp) -> Vec<String> {
    let names = names(app);
    let rows = app.details.selection().iter();
    rows.map(|i| names[i].clone()).collect()
}

#[test]
fn a_split_opens_beside_the_folder_and_ends_where_the_focus_is() {
    let (_fixture, mut app, mut host, base, calls) = start("split-life");
    let whole = app.details.pane_rect(host.size);
    assert_eq!(shown(&mut app), (vec!["left".into()], 0));
    host.event(&mut app, chord(Id::Split));
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["left".into(), "left".into()], 1));
    // Half and half, each below its own strip.
    let right = app.details.pane_rect(host.size);
    let left = app
        .on_other(|app| app.details.pane_rect((1280., 800.)))
        .unwrap();
    assert_eq!((left.x, left.w), (whole.x, whole.w / 2.));
    assert_eq!((right.x, right.w), (whole.x + whole.w / 2., whole.w / 2.));
    assert_eq!(right.y, whole.y + 28.);

    // Each has its own folder, history and rows; the bar follows the focus.
    app.navigate(&mut host, folder(base.join_segment("right")));
    settle(&mut app, &mut host);
    assert_eq!(names(&app), ["five", "four"]);
    assert_eq!(
        app.on_other(|app| names(app)).unwrap(),
        ["one", "three", "two"]
    );
    assert!(app.enabled(Control::Back));
    assert_eq!(app.on_other(|app| app.enabled(Control::Back)), Some(false));

    // The same key ends it. The pane it closes is remembered.
    host.event(&mut app, chord(Id::Split));
    assert_eq!(shown(&mut app), (vec!["right".into()], 0));
    assert_eq!(app.details.pane_rect(host.size), whole);
    paint_all(&mut app, &mut host);
    host.event(&mut app, chord(Id::Split));
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["left".into(), "right".into()], 0));
    assert_eq!(names(&app), ["one", "three", "two"]);
    no_launch(app, calls);
}

#[test]
fn a_click_gives_the_focus_and_selects_and_the_wheel_only_scrolls() {
    let (fixture, mut app, mut host, base, calls) = start("split-focus");
    for i in 0..60 {
        fs::write(fixture.0.join(format!("left/row{i:02}")), []).unwrap();
    }
    split(&mut app, &mut host, &base);
    host.event(&mut app, key(KeyName::Down, Mods::default()));
    assert_eq!(selected(&app), ["five"]);
    app.on_other(|app| app.control(&mut host, Control::Refresh));
    let end = Instant::now() + Duration::from_secs(5);
    while app.on_other(|app| names(app).len()) != Some(63) {
        assert!(Instant::now() < end, "no refresh");
        app.on_other(|app| app.poll_listing(&mut host));
        settle(&mut app, &mut host);
    }

    let left = app.on_other(|app| at(app, 1)).unwrap();
    let wheel = Event::Wheel {
        dx: 0.,
        dy: -280.,
        precise: true,
    };
    let scroll = |app: &MdfileApp| app.details.scroll_for_test();
    host.event(
        &mut app,
        Event::PointerMove {
            x: left.0,
            y: left.1,
        },
    );
    host.event(&mut app, wheel);
    assert_eq!(shown(&mut app).1, 1, "a wheel is not a click");
    assert_eq!(scroll(&app), 0.);
    assert_eq!(app.on_other(|app| scroll(app)), Some(280.));
    settle(&mut app, &mut host);

    press(&mut app, &mut host, left, 1);
    assert_eq!(shown(&mut app).1, 0);
    assert_eq!(selected(&app).len(), 1);
    assert_eq!(app.on_other(|app| selected(app)).unwrap(), ["five"]);
    // Enter now belongs to the left pane.
    paint_all(&mut app, &mut host);
    let name = selected(&app)[0].clone();
    host.event(&mut app, enter());
    assert_eq!(
        calls.recv_timeout(STORE_WAIT).unwrap(),
        fixture.0.join("left").join(name)
    );
    while app.toast.is_none() {
        let msg = host.rx.recv_timeout(STORE_WAIT).unwrap();
        app.route_message(&mut host, msg);
    }
    no_launch(app, calls);
}

#[test]
fn tab_and_f6_go_through_the_panes_from_left_to_right() {
    use Region::*;
    let (_fixture, mut app, mut host, base, calls) = start("split-tab");
    split(&mut app, &mut host, &base);
    let mut stops = |name: KeyName, shift: bool, count: usize| {
        let mods = Mods {
            shift,
            ..Mods::default()
        };
        (0..count)
            .map(|_| {
                host.event(&mut app, key(name.clone(), mods));
                paint_all(&mut app, &mut host);
                (app.window().active_tab().active_pane, app.region())
            })
            .collect::<Vec<_>>()
    };
    // Starts on the rows of the right pane.
    assert_eq!(
        stops(KeyName::F(6), false, 4),
        [(1, Address), (1, Sidebar), (0, Rows), (1, Rows)]
    );
    assert_eq!(
        stops(KeyName::F(6), true, 4),
        [(0, Rows), (0, Sidebar), (0, Address), (1, Rows)]
    );
    assert_eq!(stops(KeyName::Tab, false, 1), [(1, Header)]);
    let forward = stops(KeyName::Tab, false, 12);
    let rows = forward.iter().position(|s| *s == (0, Rows)).unwrap();
    assert_eq!(
        forward[rows..rows + 4],
        [(0, Rows), (0, Header), (1, Rows), (1, Header)]
    );
    let back = stops(KeyName::Tab, true, 14);
    let header = back.iter().position(|s| *s == (1, Header)).unwrap();
    assert_eq!(
        back[header..header + 4],
        [(1, Header), (1, Rows), (0, Header), (0, Rows)]
    );
    no_launch(app, calls);
}

#[test]
fn the_divider_drags_resets_and_moves_by_key() {
    let (_fixture, mut app, mut host, base, calls) = start("split-divider");
    split(&mut app, &mut host, &base);
    let cut = |app: &mut MdfileApp| {
        let left = app.on_other(|app| app.details.pane_rect((1280., 800.)).right());
        assert_eq!(left, Some(app.details.pane_rect((1280., 800.)).x));
        left.unwrap()
    };
    let ratio = |app: &MdfileApp| app.window().active_tab().split_ratio();
    let button = Button::Left;
    assert_eq!(cut(&mut app), 760.);
    host.event(
        &mut app,
        Event::Press {
            x: 761.,
            y: 400.,
            button,
            clicks: 1,
        },
    );
    host.event(&mut app, Event::PointerMove { x: 601., y: 300. });
    assert_eq!(cut(&mut app), 600.);
    assert_eq!(ratio(&app), 500, "saved when it is let go");
    // Far past the end, it stops where the pane can still be used.
    host.event(&mut app, Event::PointerMove { x: 0., y: 300. });
    assert_eq!(cut(&mut app), 420.);
    host.event(&mut app, Event::PointerMove { x: 501., y: 300. });
    host.event(
        &mut app,
        Event::Release {
            x: 501.,
            y: 300.,
            button,
        },
    );
    assert_eq!((cut(&mut app), ratio(&app)), (500., 250));
    assert!(app.details.selection().is_empty() && shown(&mut app).1 == 1);
    host.event(&mut app, Event::PointerMove { x: 900., y: 300. });
    assert_eq!(cut(&mut app), 500.);

    host.event(&mut app, chord(Id::DividerRight));
    assert_eq!((cut(&mut app), ratio(&app)), (552., 300));
    host.event(&mut app, chord(Id::DividerLeft));
    assert_eq!(cut(&mut app), 500.);
    let twice = Event::Press {
        x: 500.,
        y: 400.,
        button,
        clicks: 2,
    };
    host.event(&mut app, twice);
    assert_eq!((cut(&mut app), ratio(&app)), (760., 500));
    assert!(!app.divider_held());
    no_launch(app, calls);
}

#[test]
fn strips_go_to_folders_and_close_their_own_pane() {
    let (_fixture, mut app, mut host, base, calls) = start("split-strips");
    split(&mut app, &mut host, &base);
    let point = |app: &MdfileApp, part| app.part_center(part).unwrap();
    // The parent folder in the left strip, while the right pane has the focus.
    let depth = base.segments().len();
    let parent = point(&app, Part::Crumb(0, depth));
    press(&mut app, &mut host, parent, 1);
    settle(&mut app, &mut host);
    assert_eq!(app.window().active_tab().active_pane, 0);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(app.on_other(|app| leaf(app)).unwrap(), "right");
    // Pressed there, let go elsewhere: nothing.
    let close = point(&app, Part::Close(1));
    let button = Button::Left;
    host.event(
        &mut app,
        Event::Press {
            x: close.0,
            y: close.1,
            button,
            clicks: 1,
        },
    );
    host.event(
        &mut app,
        Event::Release {
            x: close.0,
            y: close.1 + 60.,
            button,
        },
    );
    assert_eq!(shown(&mut app).0.len(), 2);
    paint_all(&mut app, &mut host);
    press(&mut app, &mut host, close, 1);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(shown(&mut app).0.len(), 1);

    // The Split button does what the key does.
    paint_all(&mut app, &mut host);
    let split = point(&app, Part::Button);
    press(&mut app, &mut host, split, 1);
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app).0[1], "right");
    let split = point(&app, Part::Button);
    press(&mut app, &mut host, split, 1);
    assert_eq!(shown(&mut app).0.len(), 1);
    no_launch(app, calls);
}

#[test]
fn palette_commands_switch_swap_and_mirror() {
    let (_fixture, mut app, mut host, base, calls) = start("split-commands");
    let commands = [
        Id::SwitchPane,
        Id::SwapPanes,
        Id::SameFolder,
        Id::DividerLeft,
        Id::DividerRight,
        Id::EvenSplit,
    ];
    for id in commands {
        assert_eq!(app.command_availability(id), Err("not split"));
    }
    split(&mut app, &mut host, &base);
    assert_eq!(app.command_availability(Id::EvenSplit), Err("already even"));
    app.split_command(&mut host, Id::SwitchPane);
    assert_eq!(shown(&mut app), (vec!["left".into(), "right".into()], 0));
    app.split_command(&mut host, Id::SwapPanes);
    paint_all(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["right".into(), "left".into()], 1));
    assert_eq!(names(&app), ["one", "three", "two"], "no new read");
    app.split_command(&mut host, Id::SameFolder);
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["left".into(), "left".into()], 1));
    assert_eq!(app.on_other(|app| names(app)).unwrap(), names(&app));
    assert_eq!(app.on_other(|app| app.enabled(Control::Back)), Some(true));
    assert_eq!(
        app.command_availability(Id::SameFolder),
        Err("already the same folder")
    );
    no_launch(app, calls);
}

#[test]
fn both_panes_come_back_with_their_tab_warm_and_cold() {
    let (_fixture, mut app, mut host, base, calls) = start("split-tabs");
    split(&mut app, &mut host, &base);
    let row = at(&app, 1);
    press(&mut app, &mut host, row, 1);
    app.split_command(&mut host, Id::SwitchPane);
    paint_all(&mut app, &mut host);
    let row = at(&app, 2);
    press(&mut app, &mut host, row, 1);
    let tab = app.window().active_tab().id();
    let picked = |app: &mut MdfileApp| (selected(app), app.on_other(|app| selected(app)).unwrap());
    let before = picked(&mut app);
    assert_eq!(before, (vec!["two".to_owned()], vec!["four".to_owned()]));
    for cold in [false, true] {
        app.tab_command(&mut host, TabCommand::New);
        assert!(app.split.is_none());
        assert_eq!(app.window().tabs().len(), 2);
        let now = Instant::now() + Duration::from_secs(if cold { 61 } else { 0 });
        app.sync_tabs(&mut host, now, false);
        app.tab_command(&mut host, TabCommand::Activate(tab));
        settle(&mut app, &mut host);
        assert_eq!(shown(&mut app), (vec!["left".into(), "right".into()], 0));
        assert_eq!(picked(&mut app), before, "cold: {cold}");
        let other = app.window().tabs()[1].id();
        app.tab_command(&mut host, TabCommand::Close(other));
    }
    // From one split tab straight to another.
    app.tab_command(&mut host, TabCommand::Duplicate(tab));
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["left".into(), "right".into()], 0));
    assert_eq!(picked(&mut app), before);
    no_launch(app, calls);
}

#[test]
fn an_answer_for_the_other_pane_never_touches_the_focus() {
    let (_fixture, mut app, mut host, base, calls) = start("split-answers");
    split(&mut app, &mut host, &base);
    host.edit_address(&mut app);
    host.event(&mut app, Event::Text("half an addr".into()));
    app.on_other(|app| {
        app.navigate(&mut host, folder(base.join_segment("child")));
        assert!(!ready(app));
    });
    assert!(app.address.active(), "still typing");
    settle(&mut app, &mut host);
    assert!(app.address.active());
    assert_eq!(app.on_other(|app| leaf(app)).unwrap(), "child");
    assert_eq!(leaf(&app), "right");
    assert!(app.tabs.active.is_some());

    // A drive that goes away takes the visits of both panes, not the split.
    app.retire_drives(&DriveUpdate::disconnected('Q').unwrap(), Instant::now());
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["child".into(), "right".into()], 1));
    no_launch(app, calls);
}

#[test]
fn settings_of_the_window_reach_both_panes() {
    let (fixture, mut app, mut host, base, calls) = start("split-hidden");
    fs::write(fixture.0.join("left/.secret"), []).unwrap();
    hide(&fixture.0.join("left/.secret"));
    split(&mut app, &mut host, &base);
    let shows = |app: &MdfileApp| app.pane.as_ref().unwrap().show_hidden();
    assert!(!shows(&app));
    host.event(&mut app, chord(Id::ToggleHidden));
    settle(&mut app, &mut host);
    assert!(shows(&app) && app.on_other(|app| shows(app)) == Some(true));

    // A column is as wide in one pane as in the other, also while it is dragged.
    let edge = |app: &MdfileApp| app.details.header_edge_for_test(1);
    let gap = |app: &mut MdfileApp| {
        let other = app.on_other(|app| edge(app) - app.details.left()).unwrap();
        (edge(app) - app.details.left(), other)
    };
    let before = gap(&mut app);
    assert_eq!(before.0, before.1);
    let (x, y) = (edge(&app), app.details.pane_rect(host.size).y + 14.);
    let button = Button::Left;
    host.event(
        &mut app,
        Event::Press {
            x,
            y,
            button,
            clicks: 1,
        },
    );
    host.event(&mut app, Event::PointerMove { x: x + 30., y });
    host.event(&mut app, Event::PointerMove { x: x + 40., y });
    paint_all(&mut app, &mut host);
    assert_eq!(gap(&mut app), (before.0 + 40., before.0 + 40.));
    host.event(
        &mut app,
        Event::Release {
            x: x + 40.,
            y,
            button,
        },
    );
    paint_all(&mut app, &mut host);
    assert_eq!(gap(&mut app), (before.0 + 40., before.0 + 40.));
    no_launch(app, calls);
}

#[test]
fn each_pane_has_a_view_and_open_folders_of_its_own() {
    let (_fixture, mut app, mut host, base, calls) = start("split-tree");
    split(&mut app, &mut host, &base);
    let rows = |app: &MdfileApp| app.details.tree_rows_for_test();
    let until = |app: &mut MdfileApp, host: &mut Host, done: &dyn Fn(&mut MdfileApp) -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !done(app) {
            assert!(Instant::now() < end, "stalled at {:?}", rows(app));
            while let Ok(msg) = host.rx.try_recv() {
                app.route_message(host, msg);
            }
            settle(app, host);
        }
    };
    for (side, open) in [(1, "right"), (0, "left")] {
        if side == 0 {
            app.split_command(&mut host, Id::SwitchPane);
        }
        app.navigate(&mut host, folder(base.clone()));
        settle(&mut app, &mut host);
        host.event(&mut app, chord(Id::ViewTree));
        settle(&mut app, &mut host);
        let row = names(&app).iter().position(|n| n == open).unwrap();
        let click = at(&app, row);
        press(&mut app, &mut host, click, 1);
        host.event(&mut app, key(KeyName::Right, Mods::default()));
        let count = 3 + if side == 0 { 3 } else { 2 };
        until(&mut app, &mut host, &|app| {
            rows(app).len() == count && !rows(app).iter().any(|r| r.contains("Loading"))
        });
    }
    let left = ["0:child", "0:left+", "1:one", "1:three", "1:two", "0:right"];
    let right = ["0:child", "0:left", "0:right+", "1:five", "1:four"];
    assert_eq!(rows(&app), left);
    assert_eq!(app.on_other(|app| rows(app)).unwrap(), right);
    // The other view of one pane leaves the other pane's alone, also over a visit elsewhere.
    host.event(&mut app, chord(Id::ViewGrid));
    settle(&mut app, &mut host);
    assert!(app.details.grid_view());
    assert_eq!(app.on_other(|app| rows(app)).unwrap(), right);
    app.split_command(&mut host, Id::SwitchPane);
    let tab = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::New);
    app.tab_command(&mut host, TabCommand::Activate(tab));
    settle(&mut app, &mut host);
    until(&mut app, &mut host, &|app| rows(app) == right);
    assert_eq!(app.on_other(|app| app.details.grid_view()), Some(true));
    no_launch(app, calls);
}

#[test]
fn a_home_pane_opens_a_place_beside_a_folder() {
    let (_fixture, mut app, mut host, base, calls) = start("split-home");
    app.tab_command(&mut host, TabCommand::New);
    paint_all(&mut app, &mut host);
    host.event(&mut app, chord(Id::Split));
    paint_all(&mut app, &mut host);
    assert!(app.home() && app.on_other(|app| app.home()) == Some(true));
    app.navigate(&mut host, folder(base.join_segment("right")));
    settle(&mut app, &mut host);
    assert_eq!(shown(&mut app), (vec!["Home".into(), "right".into()], 1));
    app.split_command(&mut host, Id::SwitchPane);
    paint_all(&mut app, &mut host);
    assert!(app.home());
    app.split_command(&mut host, Id::SwitchPane);
    app.split_command(&mut host, Id::SameFolder);
    settle(&mut app, &mut host);
    assert_eq!(app.on_other(|app| names(app)).unwrap(), ["five", "four"]);
    no_launch(app, calls);
}

#[test]
fn the_selection_can_be_sent_to_the_other_pane() {
    let (fixture, mut app, mut host, base, calls) = start("split-transfer");
    let refused = |app: &MdfileApp| app.to_other_pane(Effect::Copy).err();
    assert_eq!(refused(&app), Some("not split"));
    split(&mut app, &mut host, &base);
    app.split_command(&mut host, Id::SwitchPane);
    paint_all(&mut app, &mut host);
    assert_eq!(refused(&app), Some("nothing selected"));
    let row = at(&app, 0);
    press(&mut app, &mut host, row, 1);
    let request = app.to_other_pane(Effect::Move).unwrap()();
    assert_eq!(request.effect, Effect::Move);
    assert_eq!(request.sources, [fixture.0.join("left/one")]);
    assert_eq!(request.to, base.join_segment("right"));
    app.split_command(&mut host, Id::SameFolder);
    settle(&mut app, &mut host);
    assert_eq!(refused(&app), Some("both panes show the same folder"));
    no_launch(app, calls);
}

#[test]
fn a_session_brings_both_panes_back() {
    use mdfile_core::session::Tab;
    let (fixture, mut app, mut host, base, calls) = start("split-session");
    let path = fixture.0.join("settings.ini");
    *app.session.test_store() = Some(Store::open(path.clone(), |_| true, STORE_WAIT).unwrap());
    split(&mut app, &mut host, &base);
    app.split_command(&mut host, Id::SwitchPane);
    host.event(&mut app, chord(Id::DividerRight));
    app.session
        .test_store()
        .take()
        .unwrap()
        .shutdown(STORE_WAIT)
        .unwrap();

    let store = Store::open(path, |_| true, STORE_WAIT).unwrap();
    let name = |d: &TabDescriptor| match d {
        TabDescriptor::Folder(Tab { folder, .. }) => folder.leaf_name().unwrap().to_owned(),
        TabDescriptor::Home => "Home".into(),
    };
    assert_eq!(name(&store.session().tabs()[0]), "left");
    let half = &store.session().splits()[&0];
    assert_eq!(
        (name(&half.other).as_str(), half.active_right, half.ratio),
        ("right", false, 550)
    );

    let mut next = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    *next.session.test_store() = Some(store);
    let mut host = Host::new(&mut next);
    next.start_visit(&mut host);
    settle(&mut next, &mut host);
    assert_eq!(shown(&mut next), (vec!["left".into(), "right".into()], 0));
    assert_eq!(names(&next), ["one", "three", "two"]);
    assert_eq!(next.on_other(|app| names(app)).unwrap(), ["five", "four"]);
    assert_eq!(next.window().active_tab().split_ratio(), 550);
    drop(next);
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn both_panes_can_be_read_and_worked_without_a_pointer() {
    use accesskit::{Action, ActionRequest, Role, TreeId};
    let (_fixture, mut app, mut host, base, calls) = start("split-a11y");
    split(&mut app, &mut host, &base);
    let act = |app: &mut MdfileApp, host: &mut Host, target, action| {
        host.tree = Host::frame(app);
        host.event(
            app,
            Event::Action(ActionRequest {
                target_node: target,
                target_tree: TreeId::ROOT,
                action,
                data: None,
            }),
        );
    };
    let find = |app: &MdfileApp, role: Role, label: &str| {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "Files", 1.);
        let nodes = tree.end(focus).nodes;
        let mut found = nodes
            .iter()
            .filter(|(_, n)| n.role() == role && n.label() == Some(label));
        let id = found.next().unwrap_or_else(|| panic!("no {label}")).0;
        assert!(found.next().is_none(), "two of {label}");
        id
    };
    find(&app, Role::Group, "Left pane: left");
    find(&app, Role::Group, "Right pane: right");
    let two = find(&app, Role::ListBoxOption, "two");
    act(&mut app, &mut host, two, Action::Click);
    assert_eq!(shown(&mut app).1, 0);
    assert_eq!(selected(&app), ["two"]);

    let divider = find(&app, Role::Splitter, "Divider between the panes");
    act(&mut app, &mut host, divider, Action::Increment);
    assert_eq!(app.window().active_tab().split_ratio(), 550);
    paint_all(&mut app, &mut host);
    let close = find(&app, Role::Button, "Close right pane");
    act(&mut app, &mut host, close, Action::Click);
    assert_eq!(shown(&mut app), (vec!["left".into()], 0));
    paint_all(&mut app, &mut host);
    let split = find(&app, Role::Button, "Split");
    act(&mut app, &mut host, split, Action::Click);
    settle(&mut app, &mut host);
    find(&app, Role::Button, "End split");
    assert_eq!(shown(&mut app).0, ["left", "right"]);
    no_launch(app, calls);
}

/// Set `MDFILE_SPLIT_RENDERS` to a folder to keep the pictures (mockup 08).
#[test]
fn the_split_window_looks_like_the_mockup() {
    let (fixture, mut app, mut host, base, calls) = start("split-look");
    app.sidebar.set_drives(&crate::sidebar::tests::fixtures());
    fs::create_dir(fixture.0.join("left/Edited")).unwrap();
    split(&mut app, &mut host, &base);
    app.split_command(&mut host, Id::SwitchPane);
    paint_all(&mut app, &mut host);
    let row = at(&app, 1);
    press(&mut app, &mut host, row, 1);
    for (theme, pal) in [("light", LIGHT), ("dark", mdshared_ui::theme::DARK)] {
        app.pal = pal;
        for percent in [100, 125, 150] {
            let scale = percent as f32 / 100.;
            let mut image = mdshared_text::Bitmap::new(1280 * percent / 100, 800 * percent / 100);
            let mut p = Painter::new(&mut image, &mut host.gfx, scale);
            p.fill(Rect::new(0., 0., 1280., 800.), pal.page);
            app.draw_title(&mut p, 1280., "Files", true);
            p.fill(app.skin.bar_rect(1280.), pal.bar);
            app.draw_split_button(&mut p, 1280.);
            app.draw_command_button(&mut p, 1280.);
            app.draw_content(&mut p, host.size, true, Instant::now());
            if let Some(dir) = std::env::var_os("MDFILE_SPLIT_RENDERS") {
                let file = format!("split-{theme}-{percent}.png");
                image.write_png(&PathBuf::from(dir).join(file)).unwrap();
            }
            let pixel = |x: f32, y: f32| {
                let i = ((y * scale) as usize * image.width as usize + (x * scale) as usize) * 4;
                let p = &image.pixels[i..i + 3];
                [p[2], p[1], p[0]]
            };
            let top = app.skin.bar_rect(1280.).bottom();
            // The accent line is over the left pane, which has the focus, and only there.
            assert_eq!(pixel(700., top + 0.8), pal.accent);
            assert_eq!(pixel(1000., top + 0.8), pal.page);
            assert_eq!(pixel(700., top + 10.), pal.page);
            // The hairline between the panes.
            assert_eq!(pixel(760. - 0.5 / scale, 600.), pal.line);
            assert_eq!(pixel(756., 600.), pal.page);
        }
    }
    no_launch(app, calls);
}
