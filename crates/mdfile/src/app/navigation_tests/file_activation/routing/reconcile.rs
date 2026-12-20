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

fn paint(app: &mut MdfileApp, host: &mut Host) {
    let mut image = mdshared_text::Bitmap::new(host.size.0 as _, host.size.1 as _);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut p, host.size, true, Instant::now());
    #[cfg(feature = "a11y")]
    {
        host.tree = Host::frame(app);
    }
}

fn live_barrier(app: &mut MdfileApp, host: &mut Host, remap: bool) {
    if remap {
        app.pane.as_mut().unwrap().set_filter("a", Instant::now());
        host.drain_until(app, |a| {
            !a.pane.as_ref().unwrap().view_pending() && !a.details.pending()
        });
    } else {
        host.event(app, Event::Scale(1.25));
    }
    assert!(app.page_blocks_details());
}

#[cfg(windows)]
#[test]
fn joined_pages_ime_start_survives_live_barrier() {
    for (index, start) in [Event::ImeEnabled, preedit()].into_iter().enumerate() {
        let (fixture, mut app, rx, base, _) = isolated(&format!("barrier-start-{index}"));
        fs::write(fixture.0.join("alpha"), []).unwrap();
        let calls = fake(&mut app);
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        paint(&mut app, &mut host);
        host.click(&mut app, 1, 1);
        live_barrier(&mut app, &mut host, index == 1);
        host.event(&mut app, start);
        paint(&mut app, &mut host);
        assert_eq!(app.details.selection().single(), Some(1 - index));
        assert_eq!(app.details.activation_row(), None);
        host.event(&mut app, enter());
        no_launch(app, calls);
    }
}

#[test]
fn joined_pages_ime_end_survives_live_barrier() {
    for (index, end) in [
        Event::ImeDisabled,
        Event::Preedit(None),
        Event::Text("a".into()),
    ]
    .into_iter()
    .enumerate()
    {
        let (fixture, mut app, rx, base, _) = isolated(&format!("barrier-end-{index}"));
        fs::write(fixture.0.join("alpha"), []).unwrap();
        let calls = fake(&mut app);
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        paint(&mut app, &mut host);
        host.click(&mut app, 1, 1);
        host.event(&mut app, preedit());
        live_barrier(&mut app, &mut host, index == 1);
        host.event(&mut app, end);
        paint(&mut app, &mut host);
        host.event(&mut app, enter());
        host.failed_open(&mut app);
        assert_eq!(calls.try_recv().unwrap(), fixture.0.join("alpha"));
        no_launch(app, calls);
    }
}

#[cfg(windows)]
#[test]
fn joined_pages_retirement_waits_for_deliberate_refresh() {
    use mdfile_core::location::PathRoot;
    let (_fixture, mut app, rx, base, drives) = isolated("drive-confirmation");
    let PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    let calls = fake(&mut app);
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint(&mut app, &mut host);
    // Make Focus(true) eligible for remote recovery except for retirement.
    drives.set_remote_unknown(letter);
    app.places.fixture_update = DriveUpdate::disconnected(letter);
    app.route_message(&mut host, Msg::Places);
    let generation = app.pane.as_ref().unwrap().generation();
    for event in [
        enter(),
        enter(),
        key(KeyName::Space, Mods::default()),
        Event::Focus(false),
        Event::Focus(true),
    ] {
        paint(&mut app, &mut host);
        host.event(&mut app, event);
        let pane = app.pane.as_ref().unwrap();
        assert_eq!(pane.generation(), generation);
        assert!(
            matches!(pane.phase(),PanePhase::Failed(error) if error.kind==mdfile_core::listing::ListingErrorKind::DriveChanged)
        );
        assert!(pane.active_read_id().is_none());
    }
    drives.remove_drive(letter);
    host.event(&mut app, key(KeyName::F(5), Mods::default()));
    assert_ne!(app.pane.as_ref().unwrap().generation(), generation);
    finish(&mut app, &rx);
    no_launch(app, calls);
}

#[test]
fn joined_pages_keyboard_cancels_explorer_press_but_ime_does_not() {
    let (_fixture, mut app, rx, base, _) = isolated("command-capture");
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint(&mut app, &mut host);
    let (x, y) = app.pages.explorer_center();
    for event in [
        key(KeyName::Escape, Mods::default()),
        key(KeyName::Right, Mods::default()),
        Event::MenuKey {
            mods: Mods::default(),
            repeat: false,
        },
    ] {
        host.event(&mut app, press(x, y));
        assert!(app.pages.captured());
        host.event(&mut app, event);
        host.event(&mut app, release(x, y));
        assert!(!app.pages.recovery_pending());
    }
    host.event(&mut app, press(x, y));
    host.event(&mut app, Event::ImeDisabled);
    assert!(app.pages.captured());
    host.event(&mut app, release(x, y));
    assert!(app.pages.recovery_pending());
    assert!(matches!(
        host.rx.recv_timeout(STORE_WAIT).unwrap(),
        Msg::Recovery(_)
    ));
    no_launch(app, calls);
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
fn joined_pages_lost_sidebar_focus_cannot_confirm_explorer_after_reflow() {
    let (_fixture, mut app, rx, base, _) = isolated("reflow-page");
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint(&mut app, &mut host);
    host.event(&mut app, traversal(KeyName::Tab, false));
    host.event(&mut app, traversal(KeyName::F(6), true));
    assert_eq!(app.region(), Region::Sidebar);
    host.size = (640., 420.);
    paint(&mut app, &mut host);
    host.event(&mut app, enter());
    host.event(&mut app, key(KeyName::Space, Mods::default()));
    assert!(!app.pages.recovery_pending());
    host.event(&mut app, traversal(KeyName::Tab, false));
    host.event(&mut app, enter());
    assert!(app.pages.recovery_pending());
    assert!(matches!(
        host.rx.recv_timeout(STORE_WAIT).unwrap(),
        Msg::Recovery(_)
    ));
    no_launch(app, calls);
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

#[test]
fn header_enter_sorts_without_rearming_rows_even_when_deferred() {
    for deferred in [false, true] {
        for source in [
            "pointer",
            #[cfg(feature = "a11y")]
            "focus",
            #[cfg(feature = "a11y")]
            "click",
        ] {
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
            }
            #[cfg(feature = "a11y")]
            if source != "pointer" {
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
            assert_eq!(
                app.details.input_revision(),
                revision,
                "{source} deferred={deferred}"
            );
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
        pause.send(()).unwrap();
        let deadline = Instant::now() + STORE_WAIT;
        while app.details.pending() || app.details.queued_edits() {
            assert!(Instant::now() < deadline);
            app.schedule_details(&mut host);
            std::thread::yield_now();
        }
        assert!(app.details.input_revision() > revision, "{source}");
        assert_eq!(app.region(), Region::Rows);
        assert_eq!(app.details.selection().single(), Some(0));
        no_launch(app, calls);
    }
}

#[test]
fn deferred_folder_enter_requires_an_earlier_row_takeover() {
    for sequence in ["enter-first", "home-first", "type-first", "file-first"] {
        let (fixture, mut app, rx, base, _) = isolated(sequence);
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.click(&mut app, 0, 1);
        host.event(&mut app, traversal(KeyName::F(6), true));
        host.size = (699., 800.);
        host.event(&mut app, Event::Resize { w: 699., h: 800. });
        assert!(app.details_disarmed);
        let resume = app.details.pause_worker();
        app.details.queue_current_selection();
        let home = key(KeyName::Home, Mods::default());
        let pair = match sequence {
            "enter-first" => [enter(), home],
            "home-first" => [home, enter()],
            "type-first" => [Event::Text("ch".into()), enter()],
            _ => [key(KeyName::End, Mods::default()), enter()],
        };
        for event in pair {
            host.event(&mut app, event);
        }
        resume.send(()).unwrap();
        let deadline = Instant::now() + STORE_WAIT;
        while app.details.blocks_listing() {
            assert!(Instant::now() < deadline);
            app.schedule_details(&mut host);
        }
        let expected = if matches!(sequence, "home-first" | "type-first") {
            base.join_segment("child")
        } else {
            base
        };
        assert_eq!(
            app.address.base().as_folder(),
            Some(&expected),
            "{sequence}"
        );
        no_launch(app, calls);
    }
}

#[cfg(feature = "a11y")]
#[test]
fn rejected_selection_at_capacity_cannot_rearm_or_pair_a_folder_click() {
    for (count, motion) in [(126, true), (127, false), (127, true), (128, false)] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("queue-capacity-{count}-{motion}"));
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
        let resume = app.details.pause_worker();
        app.details.queue_current_selection();
        let scroll = scroll_to(&app, &mut host, "alpha");
        for _ in 0..count {
            host.event(&mut app, scroll.clone());
        }
        if count == 128 {
            host.event(&mut app, key(KeyName::Home, Mods::default()));
        }
        host.event(&mut app, press(530., 130.));
        if motion {
            host.event(&mut app, Event::PointerMove { x: 531., y: 130. });
        }
        host.event(&mut app, release(531., 130.));
        assert_eq!(app.details.input_revision(), revision);
        assert!(app.details_disarmed);
        if count == 128 {
            app.details.check_full_queue();
        }
        resume.send(()).unwrap();
        let deadline = Instant::now() + STORE_WAIT;
        while app.details.pending() || app.details.queued_edits() {
            assert!(Instant::now() < deadline);
            app.schedule_details(&mut host);
        }
        assert_eq!(app.details.input_revision(), revision);
        assert!(app.details_disarmed);
        host.event(&mut app, enter());
        assert_eq!(app.details.activation_row(), Some(1));
        host.click(&mut app, 0, 2);
        assert_eq!(app.address.base().as_folder(), Some(&base));
        no_launch(app, calls);
    }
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
    paint(&mut app, &mut host);
    visible_focus(&app, "Details.Name", host.size());
    assert!(!host.tree.accepts(a11y::id("Details.Items")));
    host.drain_until(&mut app, |a| !a.pane.as_ref().unwrap().phase().is_loading());
    assert_eq!(app.history.origin(), Some(0));
    let deadline = Instant::now() + STORE_WAIT;
    while app.details.pending() {
        assert!(Instant::now() < deadline);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(app.details.selection().single(), Some(0));
    paint(&mut app, &mut host);
    visible_focus(&app, "Details.Name", host.size());
}
