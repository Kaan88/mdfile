use super::*;

fn saved_tabs(app: &mut MdfileApp) -> &[mdfile_core::state::TabDescriptor] {
    app.session.test_store().as_ref().unwrap().session().tabs()
}

#[test]
fn deferred_cli_duplicate_waits_for_its_own_ready() {
    use mdfile_core::state::TabDescriptor::{self, Home};
    let (fixture, mut app, _, base, _) = isolated("deferred-cli");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    let target = fixture.0.join("file");
    fs::write(&target, []).unwrap();
    app.opts.start_folder = Some(target);
    *app.session.test_store() = Some(open_store(&fixture));
    app.pane = None;
    app.start_visit(&mut host);
    let failed = |a: &MdfileApp| matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Failed(_));
    host.drain_until(&mut app, failed);
    let original = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::New);
    app.tab_command(&mut host, TabCommand::Duplicate(original));
    host.drain_until(&mut app, failed);
    assert_eq!(saved_tabs(&mut app), &[Home, Home, Home]);
    let copy = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::Close(copy));
    app.tab_command(&mut host, TabCommand::Reopen);
    host.drain_until(&mut app, failed);
    assert_eq!(saved_tabs(&mut app), &[Home, Home, Home]);
    let child = base.join_segment("child");
    app.navigate(&mut host, folder(child.clone()));
    host.drain_until(&mut app, ready);
    assert_eq!(
        saved_tabs(&mut app),
        &[Home, Home, TabDescriptor::folder(child)]
    );
    app.session
        .test_store()
        .take()
        .unwrap()
        .shutdown(STORE_WAIT)
        .unwrap();
    no_launch(app, calls);
}

#[test]
fn deferred_home_failure_survives_bulk_close_and_reopen() {
    use mdfile_core::state::TabDescriptor::{self, Home};
    for right in [false, true] {
        let (fixture, mut app, _, base, _) = isolated(&format!("deferred-home-{right}"));
        let calls = fake(&mut app);
        let mut host = Host::new(&mut app);
        *app.session.test_store() = Some(open_store(&fixture));
        app.pane = None;
        app.start_visit(&mut host);
        let keep = app.window().active_tab().id();
        app.tab_command(&mut host, TabCommand::New);
        app.navigate(&mut host, folder(base.join_segment("missing")));
        let failed =
            |a: &MdfileApp| matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Failed(_));
        host.drain_until(&mut app, failed);
        let child = base.join_segment("child");
        app.tab_command(&mut host, TabCommand::Background(child.clone()));
        if right {
            app.tab_command(&mut host, TabCommand::CloseRight(keep));
        } else {
            app.tab_command(&mut host, TabCommand::Reorder(keep, 1));
            app.tab_command(&mut host, TabCommand::CloseOthers(keep));
        }
        assert_eq!(saved_tabs(&mut app), &[Home]);
        app.tab_command(&mut host, TabCommand::Reopen);
        host.drain_until(&mut app, failed);
        assert_eq!(saved_tabs(&mut app), &[Home, Home]);
        app.tab_command(&mut host, TabCommand::Reopen);
        host.drain_until(&mut app, ready);
        app.session
            .test_store()
            .take()
            .unwrap()
            .shutdown(STORE_WAIT)
            .unwrap();
        no_launch(app, calls);
        let disk = open_store(&fixture);
        assert_eq!(
            disk.session().tabs(),
            &[Home, Home, TabDescriptor::folder(child)]
        );
        disk.shutdown(STORE_WAIT).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn deferred_disconnected_reopen_keeps_last_good_folder_until_ready() {
    use mdfile_core::{
        location::PathRoot,
        net::DriveRemote,
        state::TabDescriptor::{self, Home},
    };
    let (fixture, mut app, rx, base, drives) = isolated("deferred-disconnected");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    *app.session.test_store() = Some(open_store(&fixture));
    let child = base.join_segment("child");
    app.begin_navigation(folder(child.clone()), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    let pane = app.pane.as_mut().unwrap();
    let deadline = Instant::now() + STORE_WAIT;
    while pane.phase().is_loading() {
        assert!(Instant::now() < deadline);
        let update = pane.poll(Instant::now());
        app.details.update(pane, update);
        std::thread::yield_now();
    }
    let PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    drives.set_remote_unknown(letter);
    let update = pane.handle_watch_report(
        pane.generation(),
        vec![mdshared_app::dirwatch::Signal::Lost],
        Instant::now(),
    );
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    app.details.update(pane, update);
    app.details.layout((1280., 800.), pane.row_count());
    app.resolve_selection();
    drives.set_drive(letter, DriveRemote::Local);
    let id = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::New);
    app.tab_command(&mut host, TabCommand::Close(id));
    app.tab_command(&mut host, TabCommand::Reopen);
    assert_eq!(saved_tabs(&mut app), &[Home, TabDescriptor::folder(child)]);
    host.drain_until(&mut app, ready);
    assert_eq!(saved_tabs(&mut app), &[Home, TabDescriptor::folder(base)]);
    app.session
        .test_store()
        .take()
        .unwrap()
        .shutdown(STORE_WAIT)
        .unwrap();
    no_launch(app, calls);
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
        fs::write(fixture.0.join("child").join("visible.txt"), []).unwrap();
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
        assert_eq!(app.details.view(), view);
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
        if view == View::Grid {
            for (key, expected) in [('1', View::Details), ('2', View::Grid)] {
                host.paint_rows(&mut app);
                ctrl(&mut host, &mut app, KeyName::Char(key), true);
                assert_eq!(app.details.view(), expected);
                visit.view = expected;
                check(&mut app, &[Home, Folder(visit.clone()), other.clone()], 1);
            }
        }
        let sort = Sort {
            column: Column::Size,
            descending: true,
        };
        app.pane.as_mut().unwrap().set_sort(sort, Instant::now());
        app.resolve_selection();
        check(&mut app, &[Home, Folder(visit.clone()), other.clone()], 1);
        // A watch catch-up can already be scanning in the requested sort
        // while the displayed snapshot still has the previous one.
        host.drain_until(&mut app, |a| {
            let pane = a.pane.as_ref().unwrap();
            assert!(pane.view_error().is_none());
            pane.displayed_view().is_some_and(|v| v.sort == sort)
        });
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
        assert_eq!(app.details.view(), view);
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
