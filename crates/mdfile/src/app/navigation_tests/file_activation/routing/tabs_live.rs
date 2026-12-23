use super::*;
use crate::app::tabs::TabCommand;
mod grid;
mod lifetime;
mod ownership;
mod review;
mod tree;

fn ctrl(host: &mut Host, app: &mut MdfileApp, name: KeyName, shift: bool) {
    host.event(
        app,
        key(
            name,
            Mods {
                ctrl: true,
                shift,
                ..Default::default()
            },
        ),
    );
}

mod restore;

fn ready(app: &MdfileApp) -> bool {
    matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
}

fn title_only(app: &mut MdfileApp, host: &mut Host) {
    let mut image = mdshared_text::Bitmap::new(host.size.0 as _, host.size.1 as _);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    p.clip(app.skin.title_rect(host.size.0));
    app.draw_content(&mut p, host.size, true, Instant::now());
}

#[test]
fn grid_view_and_zoom_follow_the_tab_through_switch_and_eviction() {
    use crate::gridview::Size::*;
    use mdfile_core::state::TabDescriptor;
    let (fixture, mut app, rx, base, drives) = isolated("tabs-grid");
    // Re-created panes need the same synthetic local classification as
    // the initial fixture. Discovery is disabled in these tests.
    app.state.process.caches.net = mdfile_core::net::NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 1, 1);
    ctrl(&mut host, &mut app, KeyName::Char('2'), true);
    assert!(matches!(
        &app.window().active_tab().active_pane().unwrap().descriptor,
        TabDescriptor::Folder(t) if t.view == View::Grid
    ));
    host.paint_rows(&mut app);
    let stale = input(&mut app, enter()).unwrap();
    host.event(
        &mut app,
        Event::Press {
            x: 300.,
            y: 155.,
            button: Button::Right,
            clicks: 1,
        },
    );
    host.event(
        &mut app,
        Event::Release {
            x: 300.,
            y: 155.,
            button: Button::Right,
        },
    );
    host.event(&mut app, enter());
    assert!(app.details_disarmed);
    assert!(!app.tabs.file_pending);
    host.event(&mut app, key(KeyName::End, Mods::default()));
    host.paint_rows(&mut app);
    host.event(&mut app, Event::PointerMove { x: 300., y: 155. });
    for (dy, expected) in [
        (-1., Small),
        (-1., Small),
        (1., Medium),
        (1., Large),
        (1., Huge),
        (1., Huge),
    ] {
        host.mods.ctrl = true;
        app.route_event(
            &mut host,
            &Event::Wheel {
                dx: 0.,
                dy,
                precise: false,
            },
        );
        host.paint_rows(&mut app);
        assert_eq!(app.details.grid_size(), expected);
    }
    let id = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::Duplicate(id));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert_eq!(app.details.view(), View::Grid);
    assert_eq!(app.details.grid_size(), Medium);
    assert!(stale.matches(app.pane.as_ref().unwrap(), app.details.activation_row()));
    assert!(!app.details.current_hit(&stale));
    app.activate_file(stale, true, host.sender()).unwrap();
    assert!(!app.tabs.file_pending);
    ctrl(&mut host, &mut app, KeyName::Char('1'), true);
    assert_eq!(app.details.view(), View::Details);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('@'), true);
    assert_eq!(app.details.view(), View::Grid);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('!'), true);
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    title_only(&mut app, &mut host);
    host.click(&mut app, 0, 1);
    host.paint_rows(&mut app);
    assert_eq!(app.details.grid_size(), Huge);
    assert_eq!(app.details.view(), View::Grid);
    host.event(&mut app, enter());
    assert!(app.details_disarmed);
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    assert_eq!(app.details.view(), View::Details);
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    assert!(!app.window().tabs()[0].is_resident());
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert_eq!(app.details.view(), View::Grid);
    assert_eq!(app.details.grid_size(), Huge);
    assert_eq!(app.details.activation_row(), Some(1));
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    host.event(&mut app, key(KeyName::End, Mods::default()));
    assert!(!app.details_disarmed);
    assert_eq!(app.details.activation_row(), Some(1));
    host.paint_rows(&mut app);
    host.event(&mut app, enter());
    assert!(
        app.tabs.file_pending,
        "toast: {:?}, disarmed: {}",
        app.toast, app.details_disarmed
    );
    assert_eq!(
        calls.recv_timeout(STORE_WAIT).unwrap(),
        fixture.0.join("alpha")
    );
    no_launch(app, calls);
}

#[test]
fn title_only_redraw_does_not_enable_unpainted_tab_targets() {
    let (_fixture, mut app, rx, base, _) = isolated("tabs-title-only");
    let calls = fake(&mut app);
    let child = base.join_segment("child");
    app.places.fixture_pin(child.clone());
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    title_only(&mut app, &mut host);
    let pin = |app: &mut MdfileApp, host: &mut Host| {
        let (x, y, button) = (50., 300., Button::Left);
        host.event(
            app,
            Event::Press {
                x,
                y,
                button,
                clicks: 1,
            },
        );
        host.event(app, Event::Release { x, y, button });
    };
    pin(&mut app, &mut host);
    assert!(app.home());
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    assert!(!app.home());
    title_only(&mut app, &mut host);
    pin(&mut app, &mut host);
    assert!(ready(&app));
    host.paint_rows(&mut app);
    pin(&mut app, &mut host);
    assert_eq!(app.address.base().as_folder(), Some(&child));
    no_launch(app, calls);
}

#[test]
fn dropped_tab_press_disarms_enter_until_fresh_row_input() {
    for (row, partial) in [(0, false), (1, true)] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("tabs-dropped-{row}"));
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.paint_rows(&mut app);
        host.click(&mut app, row, 1);
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        ctrl(&mut host, &mut app, KeyName::Tab, true);
        if partial {
            title_only(&mut app, &mut host);
        }
        host.click(&mut app, 1 - row, 1);
        host.paint_rows(&mut app);
        assert_eq!(app.details.selection().single(), Some(row));
        host.event(&mut app, enter());
        assert_eq!(app.address.base().as_folder(), Some(&base));
        assert!(!app.tabs.file_pending);
        host.click(&mut app, 0, 1);
        host.event(&mut app, enter());
        assert_eq!(
            app.address.base().as_folder(),
            Some(&base.join_segment("child"))
        );
        no_launch(app, calls);
    }
}

#[test]
fn background_is_lazy_and_reopen_and_eviction_restore_names() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-lazy");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("beta"), []).unwrap();
    fs::write(fixture.0.join("child").join("item"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 1, 1);
    ctrl(&mut host, &mut app, KeyName::Enter, false);
    assert_eq!(app.window().tabs().len(), 1);
    host.click(&mut app, 0, 1);
    ctrl(&mut host, &mut app, KeyName::Enter, false);
    assert_eq!(app.window().tabs().len(), 2);
    assert!(!app.window().tabs()[1].is_resident());
    host.click(&mut app, 1, 1);
    let old = app.tabs.active.unwrap();
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("child"))
    );
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert!(app.details.selection().is_empty());
    host.click(&mut app, 0, 1);
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    assert_eq!(app.details.selection().single(), Some(1));
    assert!(app.page_blocks_details());
    host.event(&mut app, enter());
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    assert!(!app.window().tabs()[0].is_resident());
    fs::write(fixture.0.join("alpha"), []).unwrap();
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    assert!(!app.window().is_active_residency(old));
    app.route_message(&mut host, Msg::Resident(old));
    assert!(!ready(&app));
    host.drain_until(&mut app, ready);
    assert_eq!(app.details.selection().single(), Some(2));
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('w'), false);
    assert_eq!(app.details.selection().single(), Some(0));
    ctrl(&mut host, &mut app, KeyName::Char('t'), true);
    host.drain_until(&mut app, ready);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(app.details.selection().single(), Some(2));
    no_launch(app, calls);
}

#[test]
fn home_address_and_switched_history_are_independent() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-home");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 0, 1);
    host.event(&mut app, enter());
    host.drain_until(&mut app, ready);
    assert!(app.enabled(Control::Back));
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    assert!(app.home());
    assert!(!app.window().active_tab().is_resident());
    host.submit(&mut app, fixture.0.join("alpha"));
    host.drain_until(&mut app, ready);
    assert!(!app.enabled(Control::Back));
    assert_eq!(app.details.selection().single(), Some(1));
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("child"))
    );
    host.event(&mut app, key(KeyName::Backspace, Mods::default()));
    host.drain_until(&mut app, ready);
    assert_eq!(app.details.selection().single(), Some(0));
    assert!(app.enabled(Control::Forward));
    no_launch(app, calls);
}

#[test]
fn identical_generations_do_not_share_activation_or_ime() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-intent");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 1, 1);
    let old = input(&mut app, enter()).unwrap();
    host.event(&mut app, preedit());
    let id = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::Duplicate(id));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert!(old.matches(app.pane.as_ref().unwrap(), app.details.activation_row()));
    app.activate_file(old, true, host.sender()).unwrap();
    host.event(&mut app, Event::Text("child".into()));
    assert_eq!(app.details.selection().single(), Some(1));
    assert!(host.ime_clears > 0);
    no_launch(app, calls);
}

#[test]
fn home_pin_and_queued_folder_enter_cannot_redirect_each_other() {
    let (_fixture, mut app, rx, base, _) = isolated("tabs-queue");
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let child = base.join_segment("child");
    app.places.fixture_pin(child.clone());
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 0, 1);
    let resume = app.details.pause_worker();
    app.details.queue_current_selection();
    host.event(&mut app, enter());
    assert!(app.details.queued_edits());
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    resume.send(()).unwrap();
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut painter = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut painter, host.size, true, Instant::now());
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
    host.event(&mut app, Event::Release { x, y, button });
    host.drain_until(&mut app, ready);
    assert_eq!(app.address.base().as_folder(), Some(&child));
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    let deadline = Instant::now() + STORE_WAIT;
    while app.details.blocks_listing() {
        assert!(Instant::now() < deadline);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(app.details.selection().single(), Some(0));
    no_launch(app, calls);
}

#[test]
fn switching_cancels_paused_file_and_page_handoffs() {
    for recovery in [false, true] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("tabs-pause-{recovery}"));
        fs::write(fixture.0.join("alpha"), []).unwrap();
        app.begin_navigation(
            folder(if recovery {
                base.join_segment("child")
            } else {
                base
            }),
            None,
            Instant::now(),
        );
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        let (sent, calls) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        if recovery {
            app.pages.pause_recovery = Some((ready, paused));
            let mut image = mdshared_text::Bitmap::new(1280, 800);
            let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
            app.draw_content(&mut p, host.size, true, Instant::now());
            host.event(&mut app, traversal(KeyName::Tab, false));
        } else {
            let paused = std::sync::Mutex::new(paused);
            app.files = OpenController::with_preflight(
                move || {
                    ready.send(()).unwrap();
                    paused.lock().unwrap().recv_timeout(STORE_WAIT).unwrap();
                },
                move |path| {
                    sent.send(path.to_owned()).unwrap();
                    Ok(())
                },
            );
            host.paint_rows(&mut app);
            host.click(&mut app, 1, 1);
        }
        host.event(&mut app, enter());
        started.recv_timeout(STORE_WAIT).unwrap();
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        resume.send(()).unwrap();
        if recovery {
            assert_eq!(
                started.recv_timeout(STORE_WAIT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        } else {
            let wake = host.rx.recv_timeout(STORE_WAIT).unwrap();
            assert!(matches!(wake, Msg::FileOpen(_)));
            app.route_message(&mut host, wake);
            assert_eq!(
                calls.recv_timeout(STORE_WAIT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        }
        assert!(app.home());
        assert!(app.toast.is_none());
    }
}

#[test]
fn cold_return_keeps_large_selection_and_visit_ids_across_reader_restart() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-cold-history");
    let calls = fake(&mut app);
    for i in 0..300 {
        fs::write(fixture.0.join(format!("row{i}")), []).unwrap();
    }
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.event(
        &mut app,
        key(
            KeyName::Up,
            Mods {
                alt: true,
                ..Default::default()
            },
        ),
    );
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    assert_eq!(app.details.selection().len(), 301);
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    fs::write(fixture.0.join("extra"), []).unwrap();
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    host.drain_until(&mut app, ready);
    let end = Instant::now() + STORE_WAIT;
    while app.details.blocks_listing() {
        assert!(Instant::now() < end);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(app.details.selection().len(), 301);
    assert!(!app.details.selection().contains(1));
    host.event(&mut app, key(KeyName::Backspace, Mods::default()));
    host.drain_until(&mut app, ready);
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("child"))
    );
    assert!(app.enabled(Control::Forward));
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn retired_parked_visit_does_not_restore_a_replacement_file() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-retired");
    let calls = fake(&mut app);
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    fs::write(fixture.0.join("same"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 1, 1);
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    app.places.fixture_update = mdfile_core::sidebar::DriveUpdate::disconnected(letter);
    app.route_message(&mut host, Msg::Places);
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    assert!(
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Failed(e)
        if e.kind == mdfile_core::listing::ListingErrorKind::DriveChanged)
    );
    host.event(&mut app, key(KeyName::F(5), Mods::default()));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert!(app.details.selection().is_empty());
    host.event(&mut app, enter());
    no_launch(app, calls);
}
