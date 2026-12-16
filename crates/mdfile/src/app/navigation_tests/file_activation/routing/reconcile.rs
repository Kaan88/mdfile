use super::*;
use mdfile_core::sidebar::{DriveUpdate, Kind, SidebarStore, Volume};

fn press(x: f32, y: f32) -> Event {
    Event::Press {
        x,
        y,
        button: Button::Left,
        clicks: 1,
    }
}

fn release(x: f32, y: f32) -> Event {
    Event::Release {
        x,
        y,
        button: Button::Left,
    }
}

// Only the storage worker runs. Delay delivery until the window owns input.
fn restore(app: &mut MdfileApp, host: &mut Host, fixture: &Fixture, state: &str, cache: &[Volume]) {
    let dir = fixture.0.join("child");
    fs::write(dir.join("sidebar.state"), state).unwrap();
    fs::write(
        dir.join("volumes.ini"),
        mdshared_app::volumes::encode_cache(cache),
    )
    .unwrap();
    app.places.store = SidebarStore::new(dir);
    let (tx, rx) = mpsc::channel();
    app.places
        .store
        .start(move || tx.send(Msg::Places).unwrap());
    app.route_message(host, rx.recv_timeout(STORE_WAIT).unwrap());
    std::mem::take(&mut app.places.store).finish();
}

#[cfg(feature = "a11y")]
fn visible_focus(app: &MdfileApp, expected: &str, size: (f32, f32)) {
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let focus = app.build_nodes(&mut tree, "Files", 1.);
    assert_eq!(focus, a11y::id(expected));
    let frame = tree.end(focus);
    assert!(tree.accepts(focus));
    let bounds = frame
        .nodes
        .iter()
        .find(|(id, _)| *id == focus)
        .unwrap()
        .1
        .bounds()
        .unwrap();
    assert!(bounds.x0 < bounds.x1 && bounds.x1 <= f64::from(size.0));
    assert!(bounds.y0 < bounds.y1 && bounds.y1 <= f64::from(size.1));
}

#[test]
fn delayed_preferences_and_narrow_layout_never_redirect_a_pin_confirmation() {
    for scenario in ["unrelated", "collapse", "hide", "narrow", "blank", "scroll"] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("late-{scenario}"));
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        let child = base.join_segment("child");
        app.places.fixture_pin(child.clone());
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.click(&mut app, 1, 1);
        let (x, y) = match scenario {
            "blank" => (50., 600.),
            "scroll" => {
                host.size = (1280., 300.);
                (235., 100.)
            }
            _ => (50., 300.), // Videos, redirected to the disposable child
        };
        host.event(&mut app, press(x, y));
        match scenario {
            "unrelated" => {
                restore(&mut app, &mut host, &fixture, "1:001\n", &[]);
                assert!(app.sidebar.captures_pointer());
                assert_eq!(app.region(), Region::Sidebar);
            }
            "collapse" => {
                restore(&mut app, &mut host, &fixture, "1:010\n", &[]);
                assert_eq!(app.region(), Region::Sidebar);
                assert!(!app.sidebar.captures_pointer());
                #[cfg(feature = "a11y")]
                visible_focus(&app, "Sidebar.Section.0", host.size());
            }
            "hide" => restore(&mut app, &mut host, &fixture, "1:100\n", &[]),
            "narrow" => {
                host.size = (699., 800.);
                host.event(&mut app, Event::Resize { w: 699., h: 800. });
            }
            "scroll" => assert!(app.sidebar.captures_pointer()),
            _ => {}
        }
        host.event(&mut app, enter());
        host.event(&mut app, release(x, y));
        if scenario == "unrelated" {
            assert_eq!(app.address.base().as_folder(), Some(&child));
        } else {
            assert_eq!(app.address.base().as_folder(), Some(&base));
            assert_eq!(app.details.activation_row(), Some(1));
        }
        if matches!(scenario, "hide" | "narrow" | "blank") {
            host.event(&mut app, enter());
            assert!(calls.try_recv().is_err());
            host.click(&mut app, 1, 1);
            host.event(&mut app, enter());
            host.failed_open(&mut app);
            assert_eq!(calls.try_recv().unwrap(), fixture.0.join("alpha"));
        }
        no_launch(app, calls);
    }
}

#[test]
fn cached_press_stays_on_the_heading_through_confirmation_and_release() {
    for before in [false, true] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("cache-confirm-{before}"));
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        app.places.fixture_drive = Some(('Z', base.join_segment("child")));
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.click(&mut app, 1, 1);
        let volumes = [Volume::fast(r"Z:\".into(), Kind::Fixed)];
        restore(&mut app, &mut host, &fixture, "1:000\n", &volumes);
        host.event(&mut app, press(50., 365.));
        assert!(!app.sidebar.captures_pointer());
        assert_eq!(app.region(), Region::Sidebar);
        #[cfg(feature = "a11y")]
        visible_focus(&app, "Sidebar.Section.1", host.size());
        if before {
            host.event(&mut app, enter());
        }
        let mut update = DriveUpdate::disconnected('X').unwrap();
        update.rows = volumes.into();
        app.places.fixture_update = Some(update);
        app.route_message(&mut host, Msg::Places);
        host.event(&mut app, release(50., 365.));
        host.event(&mut app, enter());
        assert_eq!(app.address.base().as_folder(), Some(&base));
        no_launch(app, calls);
    }
}

#[cfg(feature = "a11y")]
fn scroll_to(app: &MdfileApp, host: &mut Host, label: &str) -> Event {
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let focus = app.build_nodes(&mut tree, "Files", 1.);
    let target_node = tree
        .end(focus)
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some(label))
        .unwrap()
        .0;
    assert!(tree.accepts(target_node));
    host.tree = tree;
    Event::Action(accesskit::ActionRequest {
        target_node,
        action: accesskit::Action::ScrollIntoView,
        target_tree: accesskit::TreeId::ROOT,
        data: None,
    })
}

#[cfg(all(windows, feature = "a11y"))]
#[test]
fn scrolling_visible_row_preserves_pending_parent_selection() {
    let (_fixture, mut app, _) = hidden_pending("scroll-reveal");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    let scroll = scroll_to(&app, &mut host, "visible");
    host.event(&mut app, scroll);
    finish_reveal(&mut app);
    let selected = app.details.selection().single().unwrap();
    assert_eq!(
        app.pane.as_ref().unwrap().row(selected).unwrap().name,
        "child"
    );
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn scroll_requests_cannot_rearm_an_exposed_selection() {
    let (fixture, mut app, rx, base, _) = isolated("scroll-ownership");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    host.event(&mut app, traversal(KeyName::F(6), true));
    assert_eq!(app.region(), Region::Sidebar);
    host.size = (699., 800.);
    host.event(&mut app, Event::Resize { w: 699., h: 800. });
    assert!(app.details_disarmed);
    let revision = app.details.input_revision();
    let mut request = scroll_to(&app, &mut host, "alpha");
    host.event(&mut app, request.clone());
    host.event(&mut app, enter());
    assert!(calls.try_recv().is_err());
    assert_eq!(app.details.input_revision(), revision);
    assert!(app.details_disarmed);
    if let Event::Action(req) = &mut request {
        req.action = accesskit::Action::Focus;
    }
    host.event(&mut app, request);
    host.event(&mut app, enter());
    host.failed_open(&mut app);
    assert_eq!(calls.try_recv().unwrap(), fixture.0.join("alpha"));
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn header_enter_sorts_without_rearming_rows_even_when_deferred() {
    for deferred in [false, true] {
        for source in ["pointer", "focus", "click"] {
            let (fixture, mut app, rx, base, _) = isolated(&format!("header-{source}-{deferred}"));
            let calls = fake(&mut app);
            fs::write(fixture.0.join("alpha"), []).unwrap();
            app.begin_navigation(folder(base), None, Instant::now());
            finish(&mut app, &rx);
            let mut host = Host::new(&mut app);
            host.click(&mut app, 1, 1);
            host.event(&mut app, traversal(KeyName::F(6), true));
            host.size = (699., 800.);
            host.event(&mut app, Event::Resize { w: 699., h: 800. });
            assert!(app.details_disarmed);
            let revision = app.details.input_revision();
            let paused = deferred.then(|| {
                let pause = app.details.pause_worker();
                app.details.queue_current_selection();
                pause
            });
            if source == "pointer" {
                host.event(&mut app, press(40., 97.));
                host.event(&mut app, release(40., 97.));
            } else {
                host.tree = Host::frame(&app);
                host.event(
                    &mut app,
                    Event::Action(accesskit::ActionRequest {
                        action: if source == "focus" {
                            accesskit::Action::Focus
                        } else {
                            accesskit::Action::Click
                        },
                        target_node: a11y::id("Details.Name"),
                        target_tree: accesskit::TreeId::ROOT,
                        data: None,
                    }),
                );
            }
            if !deferred {
                assert_eq!(
                    app.pane.as_ref().unwrap().sort().descending,
                    source != "focus"
                );
            }
            host.event(&mut app, key(KeyName::Up, Mods::default()));
            host.event(&mut app, Event::Text("a".into()));
            assert_eq!(app.details.input_revision(), revision, "{source} deferred={deferred}");
            assert!(app.details_disarmed);
            host.event(&mut app, enter());
            if let Some(pause) = paused {
                assert!(app.details.queued_edits());
                pause.send(()).unwrap();
                let deadline = Instant::now() + STORE_WAIT;
                while app.details.pending() || app.details.queued_edits() {
                    assert!(Instant::now() < deadline);
                    app.schedule_details(&mut host);
                    std::thread::yield_now();
                }
            }
            assert_eq!(app.region(), Region::Header);
            assert_eq!(
                app.pane.as_ref().unwrap().sort().descending,
                source == "focus"
            );
            host.event(&mut app, key(KeyName::Space, Mods::default()));
            assert_eq!(
                app.pane.as_ref().unwrap().sort().descending,
                source != "focus"
            );
            assert!(app.details_disarmed);
            assert_eq!(app.details.input_revision(), revision);
            no_launch(app, calls);
        }
    }
}

#[cfg(feature = "a11y")]
#[test]
fn queued_row_takeover_and_new_focus_epoch_classify_the_next_key_as_row_input() {
    for source in ["pointer", "accessible", "traversal"] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("projected-{source}"));
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        let pause = app.details.pause_worker();
        app.details.queue_current_selection();
        host.event(&mut app, traversal(KeyName::Tab, false));
        assert_eq!(app.region(), Region::Header);
        match source {
            "pointer" => host.click(&mut app, 1, 1),
            "accessible" => {
                let mut request = scroll_to(&app, &mut host, "alpha");
                if let Event::Action(req) = &mut request {
                    req.action = accesskit::Action::Focus;
                }
                host.event(&mut app, request);
            }
            _ => {
                host.event(&mut app, press(300., 97.));
                host.event(&mut app, release(300., 97.));
                host.event(&mut app, traversal(KeyName::Tab, true));
                assert_eq!(app.region(), Region::Rows);
            }
        }
        let revision = app.details.input_revision();
        host.event(&mut app, key(KeyName::Home, Mods::default()));
        assert_eq!(app.details.input_revision(), revision + 1, "{source}");
        pause.send(()).unwrap();
        let deadline = Instant::now() + STORE_WAIT;
        while app.details.pending() || app.details.queued_edits() {
            assert!(Instant::now() < deadline);
            app.schedule_details(&mut host);
            std::thread::yield_now();
        }
        assert_eq!(app.region(), Region::Rows);
        assert_eq!(app.details.selection().single(), Some(0));
        no_launch(app, calls);
    }
}

#[cfg(feature = "a11y")]
#[test]
fn rejected_selection_at_capacity_cannot_rearm_or_pair_a_folder_click() {
    let (fixture, mut app, rx, base, _) = isolated("queue-capacity");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    host.event(&mut app, traversal(KeyName::F(6), true));
    host.size = (699., 800.);
    host.event(&mut app, Event::Resize { w: 699., h: 800. });
    assert!(app.details_disarmed);
    let revision = app.details.input_revision();
    let release = app.details.pause_worker();
    app.details.queue_current_selection();
    let scroll = scroll_to(&app, &mut host, "alpha");
    for _ in 0..128 {
        host.event(&mut app, scroll.clone());
    }
    host.event(&mut app, key(KeyName::Home, Mods::default()));
    assert_eq!(app.details.input_revision(), revision);
    assert!(app.details_disarmed);
    host.click(&mut app, 0, 1);
    app.details.check_full_queue();
    release.send(()).unwrap();
    let deadline = Instant::now() + STORE_WAIT;
    while app.details.pending() || app.details.queued_edits() {
        assert!(Instant::now() < deadline);
        app.schedule_details(&mut host);
    }
    host.event(&mut app, enter());
    assert_eq!(app.details.activation_row(), Some(1));
    host.click(&mut app, 0, 2);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    no_launch(app, calls);
}

#[cfg(all(windows, feature = "a11y"))]
#[test]
fn queue_overflow_does_not_supersede_pending_reveal() {
    let (_fixture, mut app, _) = hidden_pending("full-queue-reveal");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    let release = app.details.pause_worker();
    app.details.queue_current_selection();
    let mut scroll = scroll_to(&app, &mut host, "visible");
    for _ in 0..128 {
        host.event(&mut app, scroll.clone());
    }
    if let Event::Action(req) = &mut scroll {
        req.action = accesskit::Action::Click;
    }
    host.event(&mut app, scroll);
    app.details.check_full_queue();
    release.send(()).unwrap();
    finish_reveal(&mut app);
    let selected = app.details.selection().single().unwrap();
    assert_eq!(
        app.pane.as_ref().unwrap().row(selected).unwrap().name,
        "child"
    );
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn reordered_drive_and_retired_heading_remain_visible() {
    let (_fixture, mut app, _, _, _) = isolated("drive-reveal");
    let mut host = Host::new(&mut app);
    host.size = (1280., 300.);
    app.sidebar
        .set_drives(&[Volume::fast(r"Z:\".into(), Kind::Fixed)]);
    host.event(&mut app, traversal(KeyName::F(6), true));
    for (changed, expected) in [('X', "Sidebar.Drive.Z"), ('Z', "Sidebar.Section.1")] {
        let mut update = DriveUpdate::disconnected(changed).unwrap();
        update.rows = ('A'..='Z')
            .map(|c| Volume::fast(format!("{c}:\\").into(), Kind::Fixed))
            .collect();
        app.places.fixture_update = Some(update);
        app.route_message(&mut host, Msg::Places);
        visible_focus(&app, expected, host.size());
    }
}

#[cfg(feature = "a11y")]
#[test]
fn back_restore_keeps_current_header_visible_despite_saved_horizontal_scroll() {
    let (_fixture, mut app, rx, base, _) = isolated("back-overflow");
    let mut host = Host::new(&mut app);
    app.details.overflow_for_test();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    host.click(&mut app, 0, 1);
    host.event(&mut app, traversal(KeyName::Tab, false));
    for _ in 0..3 {
        host.event(&mut app, key(KeyName::Right, Mods::default()));
    }
    visible_focus(&app, "Details.Size", host.size());
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let focus = app.build_nodes(&mut tree, "Files", 1.);
    assert!(
        tree.end(focus)
            .nodes
            .iter()
            .any(|(id, node)| { *id == a11y::id("Details.Name") && node.bounds().is_none() })
    );
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Back);
    host.event(&mut app, traversal(KeyName::Tab, false));
    visible_focus(&app, "Details.Name", host.size());
    host.drain_until(&mut app, |a| !a.pane.as_ref().unwrap().phase().is_loading());
    assert_eq!(app.history.origin(), Some(0));
    let deadline = Instant::now() + STORE_WAIT;
    while app.details.pending() {
        assert!(Instant::now() < deadline);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(app.details.selection().single(), Some(0));
    visible_focus(&app, "Details.Name", host.size());
}
