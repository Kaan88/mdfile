use super::*;
use mdfile_core::{completion::FileTarget, location::FolderPath};
use mdshared_ui::host::KeyPress;
use std::{fs, sync::mpsc};

mod file_activation;

fn traversal(name: KeyName, shift: bool) -> Event {
    Event::Key(KeyPress {
        name: Some(name),
        mods: Mods {
            shift,
            ..Default::default()
        },
        text: None,
        repeat: false,
    })
}

#[test]
fn sole_retired_visit_disables_back_and_keeps_forward_stack() {
    let (_fixture, mut app, rx, base, _) = isolated("sole");
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        return;
    };
    let update = mdfile_core::sidebar::DriveUpdate::disconnected(letter).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.retire_drives(&update, Instant::now());
    assert!(!app.enabled(Control::Back));
    assert!(!app.enabled(Control::Forward));
    assert!(app.history.menu(app.skin).is_none());
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    assert!(!app.enabled(Control::Back));
    assert!(app.history.menu(app.skin).is_none());
    finish(&mut app, &rx);
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    app.retire_drives(&update, Instant::now());
    assert!(!app.enabled(Control::Back));
    assert!(app.history.menu(app.skin).is_none());
    assert_eq!(
        app.history.travel(Control::Forward, &base).unwrap().1,
        Some(1)
    );
}

#[test]
fn row_down_before_tab_replays_in_rows_then_restores_header() {
    replay_down_across_traversal("row-tab", false);
}

#[test]
fn repeated_traversal_replays_header_down_only_in_header() {
    replay_down_across_traversal("row-tab-return", true);
}

fn replay_down_across_traversal(label: &str, return_to_rows: bool) {
    let (fixture, mut app, rx, base, _) = isolated(label);
    fs::write(fixture.0.join("item"), []).unwrap();
    fs::write(fixture.0.join("another"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    app.details.reveal(0);
    let resume = app.details.pause_worker();
    app.details.queue_current_selection();
    assert!(app.details.pending());
    let down = traversal(KeyName::Down, false);
    app.details.route_input(
        app.pane.as_mut().unwrap(),
        &down,
        Mods::default(),
        Instant::now(),
    );
    assert!(app.traverse(&traversal(KeyName::Tab, false), true));
    if return_to_rows {
        assert_eq!(app.region(), Region::Header);
        app.details.route_input(
            app.pane.as_mut().unwrap(),
            &down,
            Mods::default(),
            Instant::now(),
        );
        assert!(app.traverse(&traversal(KeyName::Tab, true), true));
        assert_eq!(app.region(), Region::Rows);
    }
    resume.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while app.advance_details(Instant::now()) {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    assert_eq!(app.details.selection().single(), Some(1));
    assert_eq!(
        app.region(),
        if return_to_rows {
            Region::Rows
        } else {
            Region::Header
        }
    );
}

#[test]
fn sidebar_press_survives_ime_disable_but_delivers_first_command() {
    let (_fixture, mut app, _, _, _) = isolated("pointer-ime");
    app.layout_content((1280., 800.));
    let press = Event::Press {
        x: 42.,
        y: 99.,
        button: Button::Left,
        clicks: 1,
    };
    app.route_sidebar(&press);
    assert!(!app.traverse(&Event::ImeDisabled, true));
    let release = Event::Release {
        x: 42.,
        y: 99.,
        button: Button::Left,
    };
    assert_eq!(app.capture_owner(&release), Some(Region::Sidebar));
    assert!(app.route_sidebar(&release).1.is_some());
    assert_eq!(app.region(), Region::Sidebar);
    app.route_sidebar(&press);
    let down = traversal(KeyName::Down, false);
    assert!(!app.traverse(&down, true));
    assert!(app.route_sidebar(&down).0);
    assert!(app.capture_owner(&release).is_none());
    assert!(app.route_sidebar(&release).1.is_none());
    app.sidebar.restore_preferences(Default::default());
    app.layout_content((1280., 240.));
    app.route_sidebar(&Event::Press {
        x: 232.,
        y: 91.,
        button: Button::Left,
        clicks: 1,
    });
    assert_eq!(app.region(), Region::Sidebar);
}

#[test]
fn address_tab_respects_composition_completion_and_reverse_traversal() {
    let (_fixture, mut app, _, _, _) = isolated("tabs");
    app.layout_content((1280., 800.));
    let tab = traversal(KeyName::Tab, false);
    app.address.edit_for_test();
    app.address.render_test();
    app.address
        .test_event(&Event::Preedit(mdshared_ui::textfield::Preedit::new(
            "ime".into(),
            None,
        )));
    assert!(!app.traverse(&tab, true));
    app.address.test_event(&tab);
    assert!(app.address.active());
    assert!(app.traverse(&traversal(KeyName::F(6), false), true));
    assert_eq!(app.region(), Region::Sidebar);
    app.sidebar.blur();
    app.address.show(FolderPath::new(
        mdfile_core::location::PathRoot::Drive('D'),
        vec!["Projects".into(), "mdfile".into()],
    ));
    app.address.completion_test();
    app.address.test_event(&traversal(KeyName::Down, false));
    assert!(!app.traverse(&tab, true));
    assert!(app.address.test_event(&tab).0);
    assert_eq!(app.address.draft_test(), r"D:\Projects\mdedit\");
    app.address.completion_test();
    assert!(app.traverse(&traversal(KeyName::Tab, true), true));
    assert_eq!(app.region(), Region::Header);
}

#[cfg(feature = "a11y")]
#[test]
fn address_popups_are_rooted_and_accessible_focus_never_activates() {
    use accesskit::{Action as A, ActionRequest, TreeId};
    let (_fixture, mut app, _, _, _) = isolated("popup-tree");
    app.layout_content((1280., 800.));
    app.address.show(FolderPath::new(
        mdfile_core::location::PathRoot::Drive('D'),
        vec!["Projects".into(), "mdfile".into()],
    ));
    let action = |name: &str, action| {
        Event::Action(ActionRequest {
            action,
            target_node: a11y::id(name),
            target_tree: TreeId::ROOT,
            data: None,
        })
    };
    let frame = |app: &MdfileApp, modal: bool| {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "test", 1.);
        tree.end(focus);
        assert!(tree.accepts(focus));
        assert_eq!(tree.accepts(a11y::id("Sidebar.Pin.Home")), !modal);
        tree
    };
    app.address.completion_test();
    assert!(frame(&app, false).accepts(a11y::id("AddressMenu")));
    app.address.test_event(&Event::MenuKey {
        mods: Mods::default(),
        repeat: false,
    });
    app.address.render_test();
    assert!(frame(&app, true).accepts(a11y::id("AddressEditMenu")));
    app.address.blur();
    app.address.render_test();
    for segment in ["AddressSegment0", "AddressSegment1"] {
        app.address.blur();
        if segment == "AddressSegment1" {
            app.route_sidebar(&traversal(KeyName::F(6), false));
            assert_eq!(app.region(), Region::Sidebar);
        }
        let event = action(segment, A::Focus);
        let (taken, nav) = app.address.test_event(&event);
        assert!(taken && nav.is_none());
        assert!(app.address_takeover(&event, false, taken));
        assert!(!app.sidebar.has_focus());
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "test", 1.);
        tree.end(focus);
        assert_eq!(focus, a11y::id(segment));
    }
    assert!(
        app.address
            .test_event(&action("AddressChevron2", A::Expand))
            .0
    );
    app.address.test_chevron();
    let tree = frame(&app, true);
    assert!(tree.accepts(a11y::id("AddressMenu")));
    assert!(tree.accepts(a11y::id("AddressChevron2")));
    // A request can race publication of the newly modal tree.
    assert!(!app.accepts_input(&action("Up", A::Click), |_| true));
    assert!(!app.accepts_input(&action("AddressChevron2", A::Collapse), |_| false));
    for (target, kind) in [
        ("Back", A::Expand),
        ("Up", A::Click),
        ("Sidebar.Pin.Home", A::Focus),
        ("Sidebar.Pin.Home", A::Click),
        ("Missing", A::ScrollIntoView),
    ] {
        assert!(
            !app.accepts_input(&action(target, kind), |node| tree.accepts(node)),
            "{target}"
        );
    }
    assert!(
        app.accepts_input(&action("AddressChevron2", A::Collapse), |node| tree
            .accepts(node))
    );
    assert!(
        app.address
            .test_event(&action("AddressChevron2", A::Collapse))
            .0
    );
    let closed = frame(&app, false);
    assert!(!closed.accepts(a11y::id("AddressMenu")));
    assert!(
        !app.accepts_input(&action("AddressMenu", A::Click), |node| closed
            .accepts(node))
    );
    app.address.show(FolderPath::new(
        mdfile_core::location::PathRoot::Drive('D'),
        vec!["very long directory".into(); 10],
    ));
    app.address.render_test();
    assert!(
        app.address
            .test_event(&action("AddressOverflow", A::Expand))
            .0
    );
    app.address.render_test();
    assert!(frame(&app, true).accepts(a11y::id("AddressMenu")));
}

#[test]
fn traversal_is_exclusive_and_reversible_across_the_header_and_sidebar() {
    let (_fixture, mut app, rx, base, _) = isolated("regions");
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    app.layout_content((1280., 800.));
    use Region::*;
    for (key, forward) in [
        (KeyName::Tab, vec![Header, Address, Sidebar, Rows]),
        (KeyName::F(6), vec![Address, Sidebar, Rows]),
    ] {
        for expected in &forward {
            assert!(app.traverse(&traversal(key.clone(), false), true));
            assert_eq!(app.region(), *expected);
        }
        for expected in forward.iter().rev().skip(1).chain([&Rows]) {
            assert!(app.traverse(&traversal(key.clone(), true), true));
            assert_eq!(app.region(), *expected);
        }
    }
    app.address.edit_for_test();
    assert!(app.traverse(&traversal(KeyName::F(6), false), true));
    assert_eq!(app.region(), Sidebar);
    assert!(app.traverse(&traversal(KeyName::F(6), false), true));
    assert!(app.traverse(&traversal(KeyName::Tab, false), true));
    assert_eq!(app.region(), Header);
    assert!(app.traverse(&traversal(KeyName::F(6), true), true));
    assert_eq!(app.region(), Sidebar);
    #[cfg(feature = "a11y")]
    {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "test", 1.);
        assert_eq!(focus, a11y::id("Sidebar.Section.1"));
    }
    for event in [
        Event::Text("child".into()),
        traversal(KeyName::Right, false),
        traversal(KeyName::Enter, false),
    ] {
        assert_eq!(app.keyboard_owner(&event), Some(Sidebar));
    }
    app.layout_content((699., 400.));
    assert!(!app.sidebar.has_focus());
    for _ in 0..4 {
        assert!(app.traverse(&traversal(KeyName::Tab, false), false));
        assert_ne!(app.region(), Sidebar);
    }
}

#[test]
fn reservation_reflows_input_scroll_reveal_and_accessible_bounds_before_paint() {
    let (_fixture, mut app, rx, base, _) = isolated("reservation");
    for i in 0..50 {
        fs::write(_fixture.0.join(format!("file{i}")), []).unwrap();
    }
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let press = |x, y| Event::Press {
        x,
        y,
        button: Button::Left,
        clicks: 1,
    };
    let toggle = KeyPress {
        name: Some(KeyName::Char('b')),
        mods: Mods {
            ctrl: true,
            ..Default::default()
        },
        text: None,
        repeat: false,
    };
    for (width, left) in [(699., 0.), (700., 240.), (701., 0.), (702., 240.)] {
        if width == 701. {
            assert!(app.sidebar.shortcut(&toggle).is_some());
        } else if width == 702. {
            app.sidebar.restore_preferences(Default::default());
        }
        let area = app.layout_content((width, 360.));
        assert_eq!(area.w, left);
        app.details.check_join_geometry(left, width);
        app.details.reveal(50);
        let ime = app.details.ime().unwrap();
        assert!(ime.x >= left && ime.y < 334.);
        #[cfg(feature = "a11y")]
        {
            let mut tree = a11y::Tree::new(a11y::id("root"));
            let focus = app.build_nodes(&mut tree, "test", 1.);
            let update = tree.end(focus);
            for id in ["Details.Name", "Details.Items"] {
                let bounds = update
                    .nodes
                    .iter()
                    .find(|(node, _)| *node == a11y::id(id))
                    .unwrap()
                    .1
                    .bounds()
                    .unwrap();
                assert_eq!(bounds.x0, f64::from(left + app.skin.row_inset));
                assert!(bounds.x1 <= f64::from(width));
            }
            assert_eq!(tree.accepts(a11y::id("Sidebar.Pin.Home")), left > 0.);
        }
        let thumb = app.details.scroll_thumb();
        let outside = Event::Release {
            x: 1.,
            y: 100.,
            button: Button::Left,
        };
        let now = Instant::now();
        for down in [press(left + 32., 97.), press(thumb.cx(), thumb.cy())] {
            app.details
                .route_input(app.pane.as_mut().unwrap(), &down, Mods::default(), now);
            assert_eq!(app.capture_owner(&outside), Some(Region::Rows));
            app.details
                .route_input(app.pane.as_mut().unwrap(), &outside, Mods::default(), now);
            assert!(!app.details.captured());
        }
        if left > 0. {
            app.route_sidebar(&press(30., 128.));
            let across = Event::Release {
                x: 490.,
                y: 137.,
                button: Button::Left,
            };
            assert_eq!(app.capture_owner(&across), Some(Region::Sidebar));
            assert!(app.route_sidebar(&across).1.is_none());
        }
    }
}

#[test]
fn joined_look_a() {
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;
    let (_root, details, pane) = crate::details::tests::specimen("joined");
    let mut app = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    app.details = details;
    app.pane = Some(pane);
    let folder = FolderPath::new(
        mdfile_core::location::PathRoot::Drive('D'),
        vec!["Projects".into(), "mdfile".into()],
    );
    app.address.show(folder.clone());
    app.places.fixture_pin(folder);
    app.sidebar.set_drives(&sidebar::tests::fixtures());
    let mut gfx = Gfx::new();
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        app.pal = pal;
        for pct in [100, 125, 150] {
            let scale = pct as f32 / 100.;
            let mut image = Bitmap::new(1280 * pct / 100, 800 * pct / 100);
            let mut p = Painter::new(&mut image, &mut gfx, scale);
            p.fill(Rect::new(0., 0., 1280., 800.), pal.page);
            p.fill(app.skin.bar_rect(1280.), pal.bar);
            navigation::draw(
                &mut p,
                app.skin,
                &pal,
                [true, false, true, true],
                None,
                None,
            );
            app.draw_content(&mut p, (1280., 800.), true, Instant::now());
            let pixel = |x: u32, y: u32| {
                let at = 4 * ((y * pct / 100) * image.width + x * pct / 100) as usize;
                [image.pixels[at + 2], image.pixels[at + 1], image.pixels[at]]
            };
            assert_eq!(pixel(230, 200), pal.pane);
            assert_eq!(pixel(500, 350), pal.on);
            assert_eq!(pixel(500, 410), app.skin.row_hover[usize::from(pal.dark)]);
            if let Some(dir) = std::env::var_os("MDFILE_SIDEBAR_RENDERS") {
                image
                    .write_png(&PathBuf::from(dir).join(format!("app-{theme}-{pct}.png")))
                    .unwrap();
            }
        }
    }
}

#[test]
fn recheck_back_from_retired_commit_skips_it_but_incoming_failure_returns_to_origin() {
    use mdfile_core::sidebar::DriveUpdate;
    let (_fixture, mut app, rx, base, _) = isolated("retired-back");
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        return;
    };
    // Seed another drive in the stack only; all actual reads use the temp fixture.
    let previous = FolderPath::new(
        mdfile_core::location::PathRoot::Drive(if letter == 'Z' { 'Y' } else { 'Z' }),
        vec!["previous".into()],
    );
    let pane = app.pane.as_ref().unwrap();
    app.history
        .request(pane, None, previous.clone(), app.details.input_revision());
    app.history.commit(pane);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    assert_eq!(app.history.origin(), Some(1));
    app.begin_navigation(folder(base.join_segment("missing")), None, Instant::now());
    finish(&mut app, &rx);
    assert_eq!(app.history.travel(Control::Back, &base).unwrap().1, Some(1));
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    app.retire_drives(&DriveUpdate::disconnected(letter).unwrap(), Instant::now());
    assert_eq!(
        app.history.travel(Control::Back, &base).unwrap().0.folder,
        previous
    );
    assert_eq!(app.history.menu(app.skin).unwrap().items.len(), 1);
}

#[test]
fn recheck_retirement_disarms_controls_before_first_commit() {
    use mdfile_core::sidebar::DriveUpdate;
    let (_fixture, mut app, _, base, _) = isolated("disarm");
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        return;
    };
    app.begin_navigation(folder(base), None, Instant::now());
    let up = Target::Nav(Control::Up);
    app.pressed.press(up);
    app.retire_drives(
        &DriveUpdate::disconnected(if letter == 'Z' { 'Y' } else { 'Z' }).unwrap(),
        Instant::now(),
    );
    assert!(app.pressed.is(&up));
    app.retire_drives(&DriveUpdate::disconnected(letter).unwrap(), Instant::now());
    assert_eq!(app.pressed.release(Some(&up)), None);
}

#[test]
fn retired_back_slot_cannot_restore_selection_scroll_or_hidden_view() {
    use mdfile_core::{location::PathRoot, sidebar::DriveUpdate};
    let (fixture, mut app, rx, base, _) = isolated("retire-back");
    let PathRoot::Drive(letter) = *base.root() else {
        return;
    };
    for n in 0..60 {
        fs::write(fixture.0.join(format!("item{n}")), []).unwrap();
    }
    // A visit that shows hidden items, to reach one of them.
    let dest = Destination {
        folder: base.clone(),
        select: Some(FileTarget {
            name: "item0".into(),
            hidden: true,
        }),
    };
    app.begin_navigation(dest, None, Instant::now());
    finish(&mut app, &rx);
    app.details.reveal(55);
    assert!(app.details.scroll_offset() > 0. && !app.details.selection().is_empty());
    assert!(app.pane.as_ref().unwrap().show_hidden());
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    assert!(app.history.hidden(Some(0)));
    app.show_history();
    assert!(app.history_menu.is_some());
    // Retiring the history model does not depend on a pane or current target.
    let pane = app.pane.take();
    app.retire_drives(&DriveUpdate::disconnected(letter).unwrap(), Instant::now());
    assert!(app.history_menu.is_none());
    assert!(!app.history.hidden(Some(0)));
    assert_eq!(app.history.origin(), None);
    app.pane = pane;
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    assert!(app.details.selection().is_empty());
    assert_eq!(app.details.scroll_offset(), 0.);
    assert_eq!(app.history.origin(), Some(0));
    assert!(!app.pane.as_ref().unwrap().show_hidden());
}

#[test]
fn drive_retirement_discards_queued_reveal_and_rollback_without_losing_unrelated_visit() {
    use mdfile_core::{location::PathRoot, sidebar::DriveUpdate};
    let (_fixture, mut app, rx, base, _) = isolated("retire");
    let PathRoot::Drive(local) = *base.root() else {
        return;
    };
    let other = if local == 'Z' { 'Y' } else { 'Z' };
    let now = Instant::now();
    app.begin_navigation(folder(base.clone()), None, now);
    finish(&mut app, &rx);
    app.details.reveal(0);
    let pending = Destination {
        folder: FolderPath::new(PathRoot::Drive(other), vec!["docs".into()]),
        select: Some(FileTarget {
            name: "file.txt".into(),
            hidden: true,
        }),
    };
    app.queued_visit = Some((pending, None));
    app.retire_drives(&DriveUpdate::disconnected(other).unwrap(), now);
    assert!(app.queued_visit.is_none());
    assert_eq!(app.details.selection().single(), Some(0));
    assert!(app.history.origin().is_some());
    let release = app.details.pause_worker();
    app.hidden_reveal = Some((
        app.pane.as_ref().unwrap().generation(),
        app.details.input_revision(),
    ));
    app.select_name = Some("child".into());
    app.select_parent_entry = true;
    app.retire_drives(&DriveUpdate::disconnected(local).unwrap(), now);
    assert!(app.history.origin().is_none());
    assert!(app.select_name.is_none() && app.hidden_reveal.is_none() && !app.select_parent_entry);
    assert!(!app.details.pending());
    let _ = release.send(());
    app.advance_details(now);
    assert!(app.details.selection().is_empty());
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Failed(_)
    ));
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    assert!(app.details.selection().is_empty());
    assert_eq!(app.history.origin(), Some(0));
}

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn folder(folder: FolderPath) -> Destination {
    Destination {
        folder,
        select: None,
    }
}

fn finish(app: &mut MdfileApp, rx: &mpsc::Receiver<()>) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if app.queued_visit.is_some() {
            app.advance_details(Instant::now());
            assert!(Instant::now() < end);
            std::thread::yield_now();
            continue;
        }
        let pane = app.pane.as_mut().unwrap();
        let update = pane.poll(Instant::now());
        if update.changed {
            app.details.update(pane, update);
            app.details.layout((1280., 800.), pane.row_count());
        }
        app.resolve_selection();
        let pane = app.pane.as_mut().unwrap();
        let deadline = pane.next_deadline().unwrap_or(end).min(end);
        if !pane.phase().is_loading() && !pane.view_pending() {
            return;
        }
        assert!(Instant::now() < end);
        let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

fn isolated(
    label: &str,
) -> (
    Fixture,
    MdfileApp,
    mpsc::Receiver<()>,
    FolderPath,
    Arc<mdfile_core::net::MappedDriveTable>,
) {
    let root = std::env::temp_dir().join(format!("mdfile-review-{label}-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Fixture(root);
    fs::create_dir(fixture.0.join("child")).unwrap();
    let base = navigation::start_folder(&fixture.0).unwrap();
    let mut app = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    let (tx, rx) = mpsc::sync_channel(1);
    let drives = Arc::new(mdfile_core::net::MappedDriveTable::new());
    app.pane = Some(real_pane_listing(
        &mdfile_core::net::NetServices::with_classifier(drives.clone()),
        move || {
            let _ = tx.try_send(());
        },
    ));
    (fixture, app, rx, base, drives)
}

#[test]
fn recheck_accepted_draft_ends_when_travel_queued() {
    let (fixture, mut app, rx, base, _) = isolated("draft");
    for n in 0..300 {
        fs::write(fixture.0.join(format!("row{n}")), []).unwrap();
    }
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    app.details.route_input(
        app.pane.as_mut().unwrap(),
        &Event::Key(KeyPress {
            name: Some(KeyName::Char('a')),
            mods: ctrl,
            text: None,
            repeat: false,
        }),
        ctrl,
        Instant::now(),
    );
    let release = app.details.pause_worker();
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    app.address.edit_for_test();
    assert!(app.address.active());
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    assert!(app.queued_visit.is_some());
    assert!(!app.address.active());
    assert!(app.cancel_queued_visit());
    assert!(app.queued_visit.is_none());
    app.address.edit_for_test();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    assert!(app.queued_visit.is_some());
    app.address.edit_for_test();
    release.send(()).unwrap();
    app.advance_details(Instant::now());
    assert!(app.queued_visit.is_none());
    assert!(app.address.active());
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("child"))
    );
}

#[test]
fn recheck_truncated_forward_id_does_not_alias_new_visit() {
    let (fixture, mut app, rx, base, _) = isolated("truncate");
    fs::create_dir(fixture.0.join("other")).unwrap();
    for path in [base.clone(), base.join_segment("child")] {
        app.begin_navigation(folder(path), None, Instant::now());
        finish(&mut app, &rx);
    }
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    let prior = app.history.visit_id(1);
    let old = app.history.destination(1);
    let other = base.join_segment("other");
    app.begin_navigation(folder(other.clone()), None, Instant::now());
    finish(&mut app, &rx);
    assert_ne!(app.history.visit_id(1), prior);
    app.queued_visit = Some((old, Some(prior)));
    app.advance_details(Instant::now());
    assert_eq!(app.address.base().as_folder(), Some(&other));
    assert!(app.queued_visit.is_none());
}

#[test]
fn recheck_queued_back_survives_rollover_and_rejects_evicted_visit() {
    let (fixture, mut app, rx, base, _) = isolated("rollover");
    for n in 0..300 {
        fs::write(fixture.0.join(format!("row{n}")), []).unwrap();
    }
    let child = base.join_segment("child");
    for n in 0..64 {
        let path = if n % 2 == 0 {
            child.clone()
        } else {
            base.clone()
        };
        app.begin_navigation(folder(path), None, Instant::now());
        finish(&mut app, &rx);
    }
    let plain = Mods::default();
    let ctrl = Mods {
        ctrl: true,
        ..plain
    };
    app.details.route_input(
        app.pane.as_mut().unwrap(),
        &Event::Key(KeyPress {
            name: Some(KeyName::Char('a')),
            mods: ctrl,
            text: None,
            repeat: false,
        }),
        ctrl,
        Instant::now(),
    );
    let release = app.details.pause_worker();
    app.begin_navigation(folder(child.clone()), None, Instant::now());
    app.begin_navigation(app.history.destination(0), Some(0), Instant::now());
    let evicted = app.queued_visit.take().unwrap();
    go(&mut app, Control::Back);
    let queued = app.queued_visit.take().unwrap();
    app.show_history();
    finish(&mut app, &rx);
    assert_eq!(app.history.origin(), Some(63));
    // The first menu item was A at index 63; the last has been evicted.
    let enter = Event::Key(KeyPress {
        name: Some(KeyName::Enter),
        mods: plain,
        text: None,
        repeat: false,
    });
    assert_eq!(app.route_history(&enter), Some((Some(62), false)));
    app.history_menu.as_mut().unwrap().highlight(63);
    assert_eq!(app.route_history(&enter), Some((None, true)));
    app.history_menu = None;
    release.send(()).unwrap();
    app.queued_visit = Some(queued);
    finish(&mut app, &rx);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(app.history.origin(), Some(62));
    assert!(app.enabled(Control::Forward));
    let generation = app.pane.as_ref().unwrap().generation();
    app.queued_visit = Some(evicted);
    finish(&mut app, &rx);
    assert_eq!(generation, app.pane.as_ref().unwrap().generation());
    assert_eq!(app.history.origin(), Some(62));
}

/// A leading dot hides a file only on Unix.
fn hide(path: &std::path::Path) {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap();
        let attrib = PathBuf::from(root).join("System32/attrib.exe");
        let status = std::process::Command::new(attrib)
            .arg("+H")
            .arg(path)
            .status();
        assert!(status.unwrap().success());
    }
}

#[cfg(windows)]
fn hidden_pending(label: &str) -> (Fixture, MdfileApp, FolderPath) {
    hidden_pending_with(label, |root| fs::create_dir(root.join("visible")).unwrap())
}

#[cfg(windows)]
fn hidden_pending_with(
    label: &str,
    populate: impl FnOnce(&std::path::Path),
) -> (Fixture, MdfileApp, FolderPath) {
    let (fixture, mut app, rx, base, _) = isolated(label);
    populate(&fixture.0);
    let attrib = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/attrib.exe");
    assert!(
        std::process::Command::new(attrib)
            .arg("+H")
            .arg(fixture.0.join("child"))
            .status()
            .unwrap()
            .success()
    );
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    let end = Instant::now() + Duration::from_secs(5);
    let pane = app.pane.as_mut().unwrap();
    while pane.phase().is_loading() {
        assert!(Instant::now() < end);
        let update = pane.poll(Instant::now());
        app.details.update(pane, update);
        std::thread::yield_now();
    }
    app.details.layout((1280., 800.), pane.row_count());
    app.resolve_selection();
    let pane = app.pane.as_mut().unwrap();
    assert!(pane.view_pending() && pane.show_hidden());
    (fixture, app, base)
}

#[cfg(windows)]
fn finish_reveal(app: &mut MdfileApp) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < end);
        app.advance_details(Instant::now());
        if !app.details.blocks_listing() {
            let pane = app.pane.as_mut().unwrap();
            let update = pane.poll(Instant::now());
            if update.changed {
                app.details.update(pane, update);
                app.details.layout((1280., 800.), pane.row_count());
            }
            app.resolve_selection();
            if !app.pane.as_ref().unwrap().view_pending() && !app.details.blocks_listing() {
                break;
            }
        }
        std::thread::yield_now();
    }
}

#[cfg(windows)]
#[test]
fn late_hidden_reveal_preserves_newer_selection() {
    for kind in [
        "key",
        "click",
        "context",
        "text",
        "queued",
        #[cfg(feature = "a11y")]
        "accessible",
    ] {
        let (_fixture, mut app, _) = hidden_pending(kind);
        let mods = Mods::default();
        let key = Event::Key(KeyPress {
            name: Some(KeyName::Home),
            mods,
            text: None,
            repeat: false,
        });
        let text = Event::Text("v".into());
        let events = match kind {
            "key" => vec![key],
            "text" => vec![text],
            "queued" => vec![text, key],
            "context" => vec![Event::Press {
                x: 520.,
                y: 130.,
                button: Button::Right,
                clicks: 1,
            }],
            "click" => vec![
                Event::Press {
                    x: 520.,
                    y: 130.,
                    button: Button::Left,
                    clicks: 1,
                },
                Event::Release {
                    x: 520.,
                    y: 130.,
                    button: Button::Left,
                },
            ],
            #[cfg(feature = "a11y")]
            "accessible" => {
                let mut tree = a11y::Tree::new(a11y::id("root"));
                let focus = app.build_nodes(&mut tree, "Navigation", 1.);
                let update = tree.end(focus);
                let target_node = update
                    .nodes
                    .iter()
                    .find(|(_, n)| n.label() == Some("visible"))
                    .unwrap()
                    .0;
                vec![Event::Action(accesskit::ActionRequest {
                    target_node,
                    action: accesskit::Action::Click,
                    target_tree: accesskit::TreeId::ROOT,
                    data: None,
                })]
            }
            _ => unreachable!(),
        };
        for event in events {
            app.details
                .route_input(app.pane.as_mut().unwrap(), &event, mods, Instant::now());
        }
        if kind == "queued" {
            assert!(app.details.queued_edits());
        }
        if kind == "context" {
            assert_eq!(app.details.selection().single(), Some(0));
        }
        finish_reveal(&mut app);
        let pane = app.pane.as_ref().unwrap();
        assert_eq!(pane.row_count(), 2);
        assert_eq!(app.details.selection().single(), Some(1), "{kind}");
        assert_eq!(pane.row(1).unwrap().name, "visible");
        assert!(app.select_name.is_none());
    }
}

#[cfg(windows)]
#[test]
fn late_hidden_reveal_preserves_modal_history_enter() {
    let (_fixture, mut app, _) = hidden_pending("modal-reveal");
    app.show_history();
    assert!(app.history_menu.is_some());
    finish_reveal(&mut app);
    assert_eq!(app.details.selection().single(), Some(0));
    let enter = Event::Key(KeyPress {
        name: Some(KeyName::Enter),
        mods: Mods::default(),
        text: None,
        repeat: false,
    });
    assert_eq!(app.route_history(&enter), Some((Some(0), false)));
}

#[cfg(windows)]
#[test]
fn recheck_cancel_while_parent_reveal_pending() {
    let (_fixture, mut app, base) = hidden_pending("cancel-reveal");
    app.begin_navigation(folder(base.join_segment("missing")), None, Instant::now());
    app.cancel_navigation(Instant::now(), (1280., 800.));
    let pane = app.pane.as_ref().unwrap();
    assert!(pane.listing().is_some());
    assert_eq!(pane.content_location(), Some(app.address.base()));
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(app.history.origin(), Some(1));
}

#[cfg(windows)]
#[test]
fn recheck_hidden_retry_settles_after_visibility_rollback() {
    let (_fixture, mut app, _) = hidden_pending("rollback");
    let pane = app.pane.as_mut().unwrap();
    // Model the terminal view failure: discard the request and restore the
    // committed visibility without changing generation or losing rows.
    pane.set_show_hidden(false, Instant::now());
    for _ in 0..3 {
        app.resolve_selection();
    }
    assert!(!app.pane.as_ref().unwrap().view_pending());
    assert_eq!(app.history.origin(), Some(1));
    assert!(app.select_name.is_none());
}

#[test]
fn page_review_address_quarantine_back_and_cancel_barrier() {
    let (_fixture, mut app, rx, base, _) = isolated("page-address");
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.details.reveal(0);
    let now = Instant::now();
    let server = mdfile_core::net::ServerKey::unc("nas");
    app.pane
        .as_ref()
        .unwrap()
        .reachability()
        .record_timeout_server(&server, now);
    let Some(Action::Navigate(dest)) = app.address.submit_for_test(r"\\nas\media") else {
        panic!()
    };
    assert_eq!(dest.folder.to_path_string(), r"\\nas\media");
    app.begin_navigation(dest, None, now);
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Failed(_)
    ));
    assert!(app.enabled(Control::Back));
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.);
    let expiry = now + Duration::from_secs(30);
    for at in [now, expiry - Duration::from_millis(1), expiry] {
        assert_eq!(
            app.draw_page(&mut p, (1280., 800.), true, at),
            (at < expiry).then_some(expiry)
        );
        assert!(app.pane.as_ref().unwrap().active_read_id().is_none());
        #[cfg(feature = "a11y")]
        {
            let mut tree = a11y::Tree::new(a11y::id("window"));
            tree.begin();
            let focus = app.build_nodes(&mut tree, "fixture", 1.);
            let update = tree.end(focus);
            let label = update
                .nodes
                .iter()
                .find(|n| n.0 == a11y::id("Listing.Page"))
                .unwrap()
                .1
                .label()
                .unwrap();
            assert!(
                label.contains("request was skipped")
                    && label.contains("was temporarily marked unreachable after a timeout."),
                "{label}"
            );
            let node = &update
                .nodes
                .iter()
                .find(|n| n.0 == a11y::id("Listing.RecoveryStatus"))
                .unwrap()
                .1;
            assert_eq!(
                node.label().unwrap().contains("temporarily unavailable"),
                at < expiry
            );
        }
    }
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    assert_eq!(app.details.selection().single(), Some(0));
    let now = Instant::now();
    app.begin_navigation(folder(base.join_segment("child")), None, now);
    let pane = app.pane.as_mut().unwrap();
    pane.tick(now + Duration::from_secs(2));
    app.draw_page(&mut p, (1280., 800.), true, now);
    app.cancel_navigation(now + Duration::from_secs(2), (1280., 800.));
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Ready { .. }
    ));
    let press = Event::Press {
        x: 280.,
        y: 129.,
        button: Button::Left,
        clicks: 2,
    };
    assert!(!app.route_to_details(&press));
    assert!(!app.route_to_details(&Event::Key(KeyPress {
        name: Some(KeyName::Enter),
        text: None,
        repeat: false,
        mods: Mods::default()
    })));
    app.draw_page(&mut p, (1280., 800.), true, now);
    assert!(app.route_to_details(&press));
}

#[test]
fn page_review_cancel_retry_returns_to_origin_once() {
    for stop_return in [false, true] {
        let (_fixture, mut app, rx, base, _) = isolated("cancel-retry");
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let id = app.history.visit_id(0);
        app.details.reveal(0);
        app.begin_navigation(folder(base.join_segment("missing")), None, Instant::now());
        finish(&mut app, &rx);
        let pane = app.pane.as_mut().unwrap();
        assert!(matches!(pane.phase(), PanePhase::Failed(_)));
        pane.refresh_visible(Instant::now());
        app.pages.observe(pane);
        app.history.retry(pane, app.details.input_revision());
        assert!(pane.phase().is_loading());
        app.cancel_navigation(Instant::now(), (1280., 800.));
        assert_eq!(app.address.base().as_folder(), Some(&base));
        let pane = app.pane.as_ref().unwrap();
        assert_eq!(
            pane.target_location().and_then(|l| l.as_folder()),
            Some(&base)
        );
        if stop_return {
            app.cancel_navigation(Instant::now(), (1280., 800.));
            let pane = app.pane.as_ref().unwrap();
            assert!(matches!(pane.phase(), PanePhase::Idle));
            assert!(pane.active_read_id().is_none());
        } else {
            finish(&mut app, &rx);
            assert!(matches!(
                app.pane.as_ref().unwrap().phase(),
                PanePhase::Ready { .. }
            ));
            assert_eq!(app.details.selection().single(), Some(0));
            assert_eq!(app.history.visit_id(app.history.origin().unwrap()), id);
            assert!(!app.enabled(Control::Back));
            assert!(!app.enabled(Control::Forward));
        }
    }
}

#[test]
fn review_escape_during_return_from_failure_stops_reading() {
    let (_fixture, mut app, rx, base, _) = isolated("cancel");
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.details.reveal(0);
    app.begin_navigation(folder(base.join_segment("missing")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Back);
    app.cancel_navigation(Instant::now(), (1280., 800.));
    let pane = app.pane.as_ref().unwrap();
    assert!(matches!(pane.phase(), PanePhase::Idle));
    assert!(pane.active_read_id().is_none());
    assert_eq!(app.address.base().as_folder(), Some(&base));
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    assert_eq!(app.details.selection().single(), Some(0));
}

#[cfg(windows)]
#[test]
fn review_immediate_disconnect_and_cancel_restore_committed_rows() {
    disconnected_parent(false);
}

#[cfg(windows)]
#[test]
fn later_visit_supersedes_disconnected_parent_save() {
    disconnected_parent(true);
}

#[cfg(windows)]
fn disconnected_parent(supersede: bool) {
    let label = if supersede { "supersede" } else { "disconnect" };
    let (fixture, mut app, rx, base, drives) = isolated(label);
    let budget = Duration::from_secs(5);
    let path = fixture.0.join("settings.ini");
    let open = || mdfile_core::session::Store::open(path.clone(), |_| false, budget).unwrap();
    *app.session.test_store() = Some(open());
    let child = base.join_segment("child");
    app.begin_navigation(folder(child.clone()), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    let pane = app.pane.as_mut().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while pane.phase().is_loading() {
        assert!(Instant::now() < end);
        let update = pane.poll(Instant::now());
        app.details.update(pane, update);
        std::thread::yield_now();
    }
    let mdfile_core::location::PathRoot::Drive(letter) = base.root() else {
        panic!()
    };
    drives.set_remote_unknown(*letter);
    let update = pane.handle_watch_report(
        pane.generation(),
        vec![mdshared_app::dirwatch::Signal::Lost],
        Instant::now(),
    );
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    app.details.update(pane, update);
    app.details.layout((1280., 800.), pane.row_count());
    app.resolve_selection();
    assert_eq!(app.details.selection().single(), Some(0));
    assert_eq!(app.history.origin(), Some(1));
    drives.set_drive(*letter, mdfile_core::net::DriveRemote::Local);
    go(&mut app, Control::Back);
    app.cancel_navigation(Instant::now(), (1280., 800.));
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Disconnected { .. }
    ));
    assert_eq!(app.details.selection().single(), Some(0));
    assert_eq!(app.history.origin(), Some(1));
    let saved = |session: &mut Session| {
        let store = session.test_store().take().unwrap();
        store.shutdown(budget).unwrap();
        let disk = open();
        let tab = disk.snapshot().window.tab.clone().unwrap();
        disk.shutdown(budget).unwrap();
        tab.folder
    };
    let store = app.session.test_store().as_ref().unwrap();
    assert_eq!(store.snapshot().window.tab.as_ref().unwrap().folder, child);
    let pane = app.pane.as_mut().unwrap();
    let disconnected = pane.generation();
    pane.refresh_visible(Instant::now());
    assert!(pane.active_read_id().is_some());
    if supersede {
        // Leave before polling the recovery. A late report must not revive
        // the parent's deferred save after the next history commit.
        go(&mut app, Control::Back);
        finish(&mut app, &rx);
        let pane = app.pane.as_mut().unwrap();
        assert_ne!(pane.generation(), disconnected);
        assert_eq!(pane.content_location().unwrap().as_folder(), Some(&child));
        pane.handle_watch_report(
            disconnected,
            vec![mdshared_app::dirwatch::Signal::Lost],
            Instant::now(),
        );
        app.resolve_selection();
        // Even a fresh Ready listing for the same path isn't the old visit.
        // Hold it before history reconciliation to exercise the session guard.
        go(&mut app, Control::Up);
        let pane = app.pane.as_mut().unwrap();
        let end = Instant::now() + budget;
        while pane.phase().is_loading() {
            assert!(Instant::now() < end);
            pane.poll(Instant::now());
            std::thread::yield_now();
        }
        assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
        assert_eq!(pane.content_location().unwrap().as_folder(), Some(&base));
        app.session.installed(pane, false);
        assert_eq!(saved(&mut app.session), child);
    } else {
        let end = Instant::now() + budget;
        while !matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. }) {
            assert!(Instant::now() < end);
            finish(&mut app, &rx);
            std::thread::yield_now();
        }
        assert_eq!(app.pane.as_ref().unwrap().generation(), disconnected);
        assert_eq!(saved(&mut app.session), base);
    }
}

#[cfg(windows)]
#[test]
fn review_up_from_direct_hidden_directory() {
    let (fixture, mut app, rx, base, _) = isolated("hidden");
    let attrib = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/attrib.exe");
    assert!(
        std::process::Command::new(attrib)
            .arg("+H")
            .arg(fixture.0.join("child"))
            .status()
            .unwrap()
            .success()
    );
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    finish(&mut app, &rx);
    assert_eq!(app.details.selection().single(), Some(0));
    assert!(app.pane.as_ref().unwrap().show_hidden());
}

#[test]
fn review_queued_edit_precedes_departure() {
    let (fixture, mut app, rx, base, _) = isolated("replay");
    for i in 0..300 {
        fs::write(fixture.0.join(format!("row{i}")), []).unwrap();
    }
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    finish(&mut app, &rx);
    let pane = app.pane.as_mut().unwrap();
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    let now = Instant::now();
    app.details.route_input(
        pane,
        &Event::Key(KeyPress {
            name: Some(KeyName::Char('a')),
            mods: ctrl,
            text: None,
            repeat: false,
        }),
        ctrl,
        now,
    );
    pane.toggle_sort(mdfile_core::listing::Column::Name, now);
    finish(&mut app, &rx);
    assert!(app.details.pending());
    for event in [
        Event::Press {
            x: 640.,
            y: 130.,
            button: Button::Left,
            clicks: 1,
        },
        Event::Release {
            x: 640.,
            y: 130.,
            button: Button::Left,
        },
    ] {
        app.details
            .route_input(app.pane.as_mut().unwrap(), &event, ctrl, now);
    }
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    go(&mut app, Control::Forward);
    finish(&mut app, &rx);
    let end = Instant::now() + Duration::from_secs(5);
    while app.details.tick(app.pane.as_mut().unwrap(), Instant::now()) {
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
    assert_eq!(app.details.selection().len(), 300);
    assert!(!app.details.selection().contains(0));
}
fn go(app: &mut MdfileApp, control: Control) {
    let (dest, index) = app
        .history
        .travel(control, app.address.base().as_folder().unwrap())
        .unwrap();
    app.begin_navigation(dest, index, Instant::now());
}

#[test]
fn committed_visits_survive_failure_cancel_and_supersession() {
    let root = std::env::temp_dir().join(format!("mdfile-nav-{}-%literal%", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Fixture(root);
    for name in ["alpha", "βeta", "gamma"] {
        fs::create_dir(fixture.0.join(name)).unwrap();
    }
    let base = navigation::start_folder(&fixture.0).unwrap();
    assert_eq!(base.to_path_buf(), fixture.0);
    let child = base.join_segment("βeta");
    let mut app = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    let (tx, rx) = mpsc::sync_channel(1);
    app.pane = Some(real_pane_listing(
        &app.state.process.caches.net,
        move || {
            let _ = tx.try_send(());
        },
    ));
    app.begin_navigation(folder(child.clone()), None, Instant::now());
    finish(&mut app, &rx);
    assert!(!app.enabled(Control::Back));
    go(&mut app, Control::Up);
    finish(&mut app, &rx);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    let row = app.details.selection().single().unwrap();
    assert_eq!(app.pane.as_ref().unwrap().row(row).unwrap().name, "βeta");
    assert_eq!(
        app.target(1280., 26., 62.),
        Some(Target::Nav(Control::Back))
    );
    assert_eq!(app.target(1280., 64., 62.), None);
    assert_eq!(app.target(1280., 102., 62.), Some(Target::Nav(Control::Up)));
    assert_eq!(
        app.target(1280., 140., 62.),
        Some(Target::Nav(Control::Refresh))
    );
    assert_eq!(app.target(1280., 45., 62.), None);
    go(&mut app, Control::Back);
    app.cancel_navigation(Instant::now(), (1280., 800.));
    assert_eq!(app.details.selection().single(), Some(row));
    assert!(!app.enabled(Control::Forward));
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    assert!(app.enabled(Control::Forward));
    app.begin_navigation(folder(base.join_segment("gone")), None, Instant::now());
    finish(&mut app, &rx);
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Failed(_)
    ));
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    assert_eq!(app.address.base().as_folder(), Some(&child));
    assert!(app.enabled(Control::Forward));
    go(&mut app, Control::Forward);
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    assert_eq!(app.address.base().as_folder(), Some(&child));
    go(&mut app, Control::Forward);
    finish(&mut app, &rx);
    assert_eq!(app.details.selection().single(), Some(row));
    app.begin_navigation(
        Destination {
            folder: base.clone(),
            select: Some(FileTarget {
                name: "alpha".into(),
                hidden: false,
            }),
        },
        None,
        Instant::now(),
    );
    finish(&mut app, &rx);
    assert_eq!(app.details.selection().single(), Some(0));
    app.details.reveal(row);
    app.resolve_selection();
    assert_eq!(app.details.selection().single(), Some(row));
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    app.begin_navigation(folder(base.join_segment("gamma")), None, Instant::now());
    finish(&mut app, &rx);
    assert!(!app.enabled(Control::Forward));
    assert_eq!(app.history.menu(app.skin).unwrap().items.len(), 1);
}

#[test]
fn review_history_cancels_enter_and_consumes_dismissal_press() {
    let (_fixture, mut app, rx, base, _) = isolated("modal");
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    finish(&mut app, &rx);
    let plain = Mods::default();
    let pane = app.pane.as_mut().unwrap();
    for event in [
        Event::Text("c".into()),
        Event::Key(KeyPress {
            name: Some(KeyName::Enter),
            mods: plain,
            text: None,
            repeat: false,
        }),
    ] {
        app.details.route_input(pane, &event, plain, Instant::now());
    }
    assert!(app.details.queued_edits());
    app.show_history();
    app.advance_details(Instant::now());
    assert!(app.details.take_open().is_none());
    let dismiss = Event::Press {
        x: 520.,
        y: 130.,
        button: Button::Left,
        clicks: 1,
    };
    assert_eq!(app.route_history(&dismiss), Some((None, true)));
    app.history_menu = None;
    app.details.route_input(
        app.pane.as_mut().unwrap(),
        &Event::Press {
            x: 520.,
            y: 130.,
            button: Button::Left,
            clicks: 2,
        },
        plain,
        Instant::now(),
    );
    assert!(app.details.take_open().is_none());
}

#[cfg(feature = "a11y")]
#[test]
fn review_history_accessibility_is_modal_and_restores_focus() {
    use accesskit::{Action, ActionRequest, TreeId};
    let (_fixture, mut app, rx, base, _) = isolated("history-access");
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    finish(&mut app, &rx);
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let frame = |app: &MdfileApp, tree: &mut a11y::Tree| {
        let focus = app.build_nodes(tree, "Navigation", 1.);
        tree.end(focus);
        focus
    };
    let original = frame(&app, &mut tree);
    let action = |target_node, action| {
        Event::Action(ActionRequest {
            target_node,
            action,
            target_tree: TreeId::ROOT,
            data: None,
        })
    };
    app.show_history();
    let popup = a11y::id("history");
    let second = a11y::item_id(popup, 1);
    let focus = app.build_nodes(&mut tree, "Navigation", 1.);
    let update = tree.end(focus);
    assert_eq!(focus, a11y::item_id(popup, 0));
    assert!(
        update
            .nodes
            .iter()
            .any(|(id, node)| *id == popup && node.supports_action(Action::Collapse))
    );
    assert!(tree.accepts(second));
    assert!(!tree.accepts(original));
    assert!(!tree.accepts(a11y::id("Up")));
    assert_eq!(
        app.route_history(&action(a11y::id("Up"), Action::Click)),
        Some((None, false))
    );
    app.route_history(&action(second, Action::Focus));
    assert_eq!(frame(&app, &mut tree), second);
    assert_eq!(
        app.route_history(&action(second, Action::Click)),
        Some((Some(0), false))
    );
    assert_eq!(
        app.route_history(&action(popup, Action::Collapse)),
        Some((None, true))
    );
    app.history_menu = None;
    assert_eq!(frame(&app, &mut tree), original);
    assert!(!tree.accepts(second));
}

#[test]
fn shortcuts_match_explorer_without_stealing_modified_input() {
    let plain = Mods::default();
    let alt = Mods { alt: true, ..plain };
    let key = |name, mods, repeat| {
        navigation::shortcut(&Event::Key(KeyPress {
            name: Some(name),
            mods,
            repeat,
            text: None,
        }))
    };
    assert_eq!(key(KeyName::Backspace, plain, false), Some(Control::Back));
    for (name, control) in [
        (KeyName::Left, Control::Back),
        (KeyName::Right, Control::Forward),
        (KeyName::Up, Control::Up),
    ] {
        assert_eq!(key(name.clone(), alt, false), Some(control));
        assert_eq!(key(name.clone(), alt, true), None);
        assert_eq!(key(name, Mods { ctrl: true, ..alt }, false), None);
    }
    for (button, control) in [
        (Button::Back, Control::Back),
        (Button::Forward, Control::Forward),
    ] {
        assert_eq!(
            navigation::shortcut(&Event::Press {
                x: 0.,
                y: 0.,
                button,
                clicks: 1
            }),
            Some(control)
        );
        assert_eq!(
            navigation::shortcut(&Event::Release {
                x: 0.,
                y: 0.,
                button
            }),
            None
        );
    }
}
