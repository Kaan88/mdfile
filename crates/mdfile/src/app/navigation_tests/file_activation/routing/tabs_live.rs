use super::*;
use crate::app::tabs::TabCommand;
mod review;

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
fn restored_strip_commits_installed_sorts_reorder_reopen_and_final_tab() {
    use mdfile_core::{
        listing::{Column, Sort},
        state::TabDescriptor::{self, Folder, Home},
    };
    for view in [View::Grid, View::Tree] {
        let (fixture, mut app, _, base, _) = isolated(&format!("strip-{view:?}"));
        let calls = fake(&mut app);
        let mut host = Host::new(&mut app);
        let child = base.join_segment("child");
        let mut visit = Tab {
            folder: child.clone(),
            view,
            sort: Sort::DEFAULT,
        };
        let other = TabDescriptor::folder(base.clone());
        let mut store = open_store(&fixture);
        store
            .set_tabs(&[Home, Folder(visit.clone()), other.clone()], 1)
            .unwrap();
        store.shutdown(STORE_WAIT).unwrap();
        *app.session.test_store() = Some(open_store(&fixture));
        app.pane = None;
        app.start_visit(&mut host);
        host.drain_until(&mut app, ready);
        assert_eq!(
            app.window()
                .tabs()
                .iter()
                .filter(|t| t.is_resident())
                .count(),
            1
        );
        let check = |app: &mut MdfileApp, tabs: &[TabDescriptor], active| {
            let store = app.session.test_store().as_ref().unwrap();
            assert_eq!(store.session().tabs(), tabs);
            assert_eq!(store.session().active_index(), active);
        };
        let sort = Sort {
            column: Column::Size,
            descending: true,
        };
        app.pane.as_mut().unwrap().set_sort(sort, Instant::now());
        app.resolve_selection();
        check(&mut app, &[Home, Folder(visit.clone()), other.clone()], 1);
        host.drain_until(&mut app, |a| !a.pane.as_ref().unwrap().view_pending());
        visit.sort = sort;
        check(&mut app, &[Home, Folder(visit.clone()), other.clone()], 1);
        app.navigate(&mut host, folder(child.join_segment("missing")));
        host.drain_until(&mut app, |a| {
            matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Failed(_))
        });
        let id = app.window().active_tab().id();
        app.tab_command(&mut host, TabCommand::Reorder(id, 0));
        check(&mut app, &[Folder(visit.clone()), Home, other.clone()], 0);
        ctrl(&mut host, &mut app, KeyName::Char('w'), false);
        assert!(app.home());
        check(&mut app, &[Home, other.clone()], 0);
        ctrl(&mut host, &mut app, KeyName::Char('t'), true);
        host.drain_until(&mut app, ready);
        check(&mut app, &[Home, other, Folder(visit.clone())], 2);
        let keep = if view == View::Tree { 0 } else { 2 };
        let id = app.window().tabs()[keep].id();
        app.tab_command(&mut host, TabCommand::CloseOthers(id));
        ctrl(&mut host, &mut app, KeyName::Char('w'), false);
        app.session
            .test_store()
            .take()
            .unwrap()
            .shutdown(STORE_WAIT)
            .unwrap();
        no_launch(app, calls);
        let reopened = open_store(&fixture);
        assert_eq!(
            reopened.session().tabs(),
            &[if keep == 0 { Home } else { Folder(visit) }]
        );
        assert_eq!(reopened.session().active_index(), 0);
        reopened.shutdown(STORE_WAIT).unwrap();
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
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert!(app.details.selection().is_empty());
    host.event(&mut app, enter());
    no_launch(app, calls);
}
