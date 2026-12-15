use super::*;
use mdfile_core::sidebar::{DriveUpdate, Kind, Volume};

#[test]
fn held_drive_and_reordered_drive_focus_use_the_same_destination() {
    for reorder in [false, true] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("drive-focus-{reorder}"));
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        let child = base.join_segment("child");
        app.places.fixture_drive = Some(('Z', child.clone()));
        app.sidebar
            .set_drives(&[Volume::fast(r"Z:\".into(), Kind::Fixed)]);
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.click(&mut app, 1, 1);
        let (x, y, button) = (50., 365., Button::Left);
        host.event(
            &mut app,
            Event::Press {
                x,
                y,
                button,
                clicks: 1,
            },
        );
        assert_eq!(app.region(), Region::Sidebar);
        if reorder {
            let mut update = DriveUpdate::disconnected('X').unwrap();
            update.rows = vec![
                Volume::fast(r"Y:\".into(), Kind::Fixed),
                Volume::fast(r"Z:\".into(), Kind::Fixed),
            ];
            app.places.fixture_update = Some(update);
            app.route_message(&mut host, Msg::Places);
            assert_eq!(app.region(), Region::Sidebar);
        }
        host.event(&mut app, enter());
        assert_eq!(app.address.base().as_folder(), Some(&child));
        let generation = app.pane.as_ref().unwrap().generation();
        host.event(&mut app, Event::Release { x, y, button });
        assert_eq!(app.pane.as_ref().unwrap().generation(), generation);
        no_launch(app, calls);
    }
}

#[cfg(windows)]
#[test]
fn retired_owner_never_redirects_enter_to_the_underlying_selection() {
    use mdfile_core::location::PathRoot;
    for history in [false, true] {
        for prior_wake in [false, true] {
            let (fixture, mut app, rx, base, _) =
                isolated(&format!("owner-{history}-{prior_wake}"));
            let calls = fake(&mut app);
            fs::write(fixture.0.join("alpha"), []).unwrap();
            let other = if *base.root() == PathRoot::Drive('Z') {
                'Y'
            } else {
                'Z'
            };
            let previous = FolderPath::new(PathRoot::Drive(other), vec!["previous".into()]);
            let pane = app.pane.as_ref().unwrap();
            app.history
                .request(pane, None, previous, app.details.input_revision());
            app.history.commit(pane);
            app.begin_navigation(folder(base), None, Instant::now());
            finish(&mut app, &rx);
            let mut host = Host::new(&mut app);
            host.click(&mut app, 1, 1);
            if history {
                app.open_history(&mut host);
                assert!(app.history_menu.is_some());
            } else {
                app.sidebar
                    .set_drives(&[Volume::fast(format!("{other}:\\").into(), Kind::Fixed)]);
                host.event(&mut app, traversal(KeyName::F(6), true));
                assert_eq!(app.region(), Region::Sidebar);
            }
            app.places.fixture_update = DriveUpdate::disconnected(other);
            if prior_wake {
                app.route_message(&mut host, Msg::Places);
            }
            host.event(&mut app, enter());
            host.event(&mut app, enter());
            if !history {
                assert_eq!(app.region(), Region::Sidebar);
            }
            assert!(app.history_menu.is_none());
            assert_eq!(app.details.activation_row(), Some(1));
            assert!(calls.try_recv().is_err());
            // A fresh selection restores normal admission.
            host.click(&mut app, 1, 1);
            host.event(&mut app, enter());
            host.failed_open(&mut app);
            assert_eq!(calls.try_recv().unwrap(), fixture.0.join("alpha"));
            no_launch(app, calls);
        }
    }
}

#[cfg(windows)]
#[test]
fn admitted_open_observes_retirement_even_after_travel() {
    use mdfile_core::location::PathRoot;
    use std::sync::Mutex;
    for replaced in [true, false] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("paused-{replaced}"));
        let PathRoot::Drive(letter) = *base.root() else {
            panic!()
        };
        let (started, waiting) = mpsc::channel();
        let (release, paused) = mpsc::channel();
        let paused = Mutex::new(paused);
        let (sent, calls) = mpsc::channel();
        app.files = OpenController::with_preflight(
            move || {
                started.send(()).unwrap();
                paused.lock().unwrap().recv_timeout(STORE_WAIT).unwrap();
            },
            move |path| {
                sent.send(path.to_owned()).unwrap();
                Ok(())
            },
        );
        let file = fixture.0.join("alpha");
        fs::write(&file, []).unwrap();
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.click(&mut app, 1, 1);
        host.event(&mut app, enter());
        waiting.recv_timeout(STORE_WAIT).unwrap();
        app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
        finish(&mut app, &rx);
        let other = if letter == 'Z' { 'Y' } else { 'Z' };
        app.places.fixture_update =
            DriveUpdate::disconnected(if replaced { letter } else { other });
        app.route_message(&mut host, Msg::Places);
        if replaced {
            fs::remove_file(&file).unwrap();
            fs::write(&file, b"replacement").unwrap();
        }
        release.send(()).unwrap();
        let message = host.rx.recv_timeout(STORE_WAIT).unwrap();
        assert!(matches!(message, Msg::FileOpen(_)));
        app.route_message(&mut host, message);
        if replaced {
            assert!(app.toast.as_deref().unwrap().contains("Drive changed"));
        } else {
            assert_eq!(calls.try_recv().unwrap(), file);
        }
        no_launch(app, calls);
    }
}

#[test]
fn held_destination_owns_enter_and_release_cannot_navigate_twice() {
    let (fixture, mut app, rx, base, _) = isolated("held-destination");
    fs::write(fixture.0.join("alpha"), []).unwrap();
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let child = base.join_segment("child");
    app.places.fixture_pin(child.clone());
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    let (x, y, button) = (50., 300., Button::Left);
    host.event(
        &mut app,
        Event::Press {
            x,
            y,
            button,
            clicks: 1,
        },
    );
    assert_eq!(app.region(), Region::Sidebar);
    host.event(&mut app, enter());
    assert_eq!(app.address.base().as_folder(), Some(&child));
    let generation = app.pane.as_ref().unwrap().generation();
    host.event(&mut app, Event::Release { x, y, button });
    assert_eq!(app.pane.as_ref().unwrap().generation(), generation);
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn editor_owns_confirmation_before_first_preedit() {
    let (_fixture, mut app, rx, base, _) = isolated("early-composition");
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    for end in [
        Event::Text("draft".into()),
        Event::ImeDisabled,
        Event::Preedit(None),
    ] {
        host.edit_address(&mut app);
        host.event(&mut app, Event::ImeEnabled);
        host.event(&mut app, enter());
        host.event(&mut app, traversal(KeyName::Tab, false));
        assert_eq!(app.region(), Region::Address);
        assert!(app.address.owns_tab(false));
        host.event(&mut app, end);
        assert!(!app.address.owns_tab(false));
        host.event(&mut app, traversal(KeyName::Tab, false));
        assert_eq!(app.region(), Region::Sidebar);
    }
    host.edit_address(&mut app);
    host.event(&mut app, Event::ImeEnabled);
    host.event(&mut app, traversal(KeyName::F(6), false));
    assert_eq!(app.region(), Region::Sidebar);
    host.edit_address(&mut app);
    assert!(!app.address.owns_tab(false));
    host.event(&mut app, Event::ImeEnabled);
    app.begin_navigation(folder(base), None, Instant::now());
    host.edit_address(&mut app);
    assert!(!app.address.owns_tab(false));
    no_launch(app, calls);
}

#[test]
fn traversal_preserves_back_bookmark_and_requested_file_without_stealing_focus() {
    let (fixture, mut app, rx, base, _) = isolated("traverse-visit");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    fs::write(fixture.0.join("beta"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Back);
    host.event(&mut app, traversal(KeyName::Tab, false));
    finish(&mut app, &rx);
    let deadline = Instant::now() + STORE_WAIT;
    while app.details.pending() {
        assert!(Instant::now() < deadline);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(app.region(), Region::Header);
    assert_eq!(app.details.selection().single(), Some(1));
    app.begin_navigation(
        Destination {
            folder: base,
            select: Some(FileTarget {
                name: "beta".into(),
                hidden: false,
            }),
        },
        None,
        Instant::now(),
    );
    host.event(&mut app, traversal(KeyName::Tab, false));
    finish(&mut app, &rx);
    assert_eq!(app.region(), Region::Header);
    assert_eq!(app.details.selection().single(), Some(2));
    no_launch(app, calls);
}
