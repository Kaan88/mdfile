use super::*;

fn switch_away(host: &mut Host, app: &mut MdfileApp, expire: bool) {
    ctrl(host, app, KeyName::Char('t'), false);
    if expire {
        let at = app.window().next_eviction().unwrap();
        app.sync_tabs(host, at, false);
    }
}

#[test]
fn streamed_user_selection_wins_over_explicit_and_history_even_after_two_restarts() {
    for (back, expire, remove) in [
        (false, false, false),
        (true, true, false),
        (false, true, true),
    ] {
        let (fixture, mut app, rx, base, drives) =
            isolated(&format!("tabs-stream-owner-{back}-{remove}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        let dir = fixture.0.join("child");
        for n in 0..80 {
            fs::write(dir.join(format!("file{n:02}")), []).unwrap();
        }
        let child = base.join_segment("child");
        let mut host = Host::new(&mut app);
        host.size.1 = 240.;
        if back {
            app.begin_navigation(folder(child.clone()), None, Instant::now());
            finish(&mut app, &rx);
            host.paint_rows(&mut app);
            host.click(&mut app, 0, 1);
        }
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let pane = app.pane.as_mut().unwrap();
        pane.set_batch_options(
            pane.batch_options()
                .with_max_entries(1)
                .with_max_pending_batches(1),
        );
        if back {
            host.event(&mut app, key(KeyName::Backspace, Mods::default()));
        } else {
            app.navigate(
                &mut host,
                Destination {
                    folder: child.clone(),
                    select: Some(mdfile_core::completion::FileTarget {
                        name: "file00".into(),
                        hidden: false,
                    }),
                },
            );
        }
        host.drain_until(&mut app, |a| a.pane.as_ref().unwrap().row_count() >= 15);
        assert!(app.pane.as_ref().unwrap().is_provisional());
        host.paint_rows(&mut app);
        host.event(&mut app, key(KeyName::End, Mods::default()));
        // Arrival order is filesystem-dependent. Pick a different identity
        // from both the explicit target and the Back bookmark.
        if app
            .pane
            .as_ref()
            .unwrap()
            .row(app.details.selection().single().unwrap())
            .unwrap()
            .name
            == "file00"
        {
            host.event(&mut app, key(KeyName::Up, Mods::default()));
        }
        let pane = app.pane.as_ref().unwrap();
        let name = pane
            .row(app.details.selection().single().unwrap())
            .unwrap()
            .name
            .to_owned();
        assert_ne!(name, "file00");
        assert!(app.details.scroll_offset() > 0.);
        let tab = Tab {
            folder: child.clone(),
            view: View::Details,
            sort: pane.sort(),
        };
        let top = app.details.tab_state(pane, tab.clone()).scroll.top.unwrap();
        switch_away(&mut host, &mut app, false);
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        switch_away(&mut host, &mut app, expire);
        for n in 0..5 {
            fs::write(dir.join(format!("added{n}")), []).unwrap();
        }
        if remove {
            fs::remove_file(dir.join(&name)).unwrap();
        }
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        let pane = app.pane.as_ref().unwrap();
        if remove {
            host.event(&mut app, enter());
            assert!(!app.tabs.file_pending);
            assert!(app.details.selection().is_empty());
            no_launch(app, calls);
        } else {
            assert_eq!(
                pane.row(app.details.selection().single().unwrap())
                    .unwrap()
                    .name,
                name
            );
            assert!(app.details.scroll_offset() > 0.);
            // A top anchor close to the end may be clamped by the viewport.
            if pane.listing().unwrap().row_of(&dir.join(&top)).unwrap() < 75 {
                assert_eq!(app.details.tab_state(pane, tab).scroll.top, Some(top));
            }
            host.event(&mut app, enter());
            assert!(
                app.tabs.file_pending,
                "back={back}, blocked={}, toast={:?}",
                app.details_disarmed, app.toast
            );
            assert_eq!(calls.recv_timeout(STORE_WAIT).unwrap(), dir.join(name));
        }
    }
}

#[test]
fn large_stream_bookmark_restores_only_arrived_names() {
    let (fixture, mut app, _rx, base, drives) = isolated("tabs-stream-bulk");
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    for n in 0..330 {
        fs::write(fixture.0.join(format!("row{n:03}")), []).unwrap();
    }
    let mut host = Host::new(&mut app);
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(10)
            .with_max_pending_batches(1),
    );
    app.begin_navigation(folder(base), None, Instant::now());
    host.drain_until(&mut app, |a| a.pane.as_ref().unwrap().row_count() >= 270);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    let names = |a: &MdfileApp| {
        a.details
            .selection()
            .iter()
            .map(|i| a.pane.as_ref().unwrap().row(i).unwrap().name.to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let selected = names(&app);
    assert!((270..331).contains(&selected.len()));
    switch_away(&mut host, &mut app, false);
    let end = Instant::now() + STORE_WAIT;
    while app.window().tabs()[0].is_resident() {
        assert!(Instant::now() < end);
        let at = app.window().next_eviction().unwrap();
        app.sync_tabs(&mut host, at, false);
        std::thread::yield_now();
    }
    fs::write(fixture.0.join("added"), []).unwrap();
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    host.drain_until(&mut app, ready);
    while app.details.blocks_listing() {
        assert!(Instant::now() < end);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(names(&app), selected);
    host.paint_rows(&mut app);
    host.event(&mut app, enter());
    no_launch(app, calls);
}

#[test]
fn hidden_replay_updates_duplicate_and_reopened_copy() {
    for duplicate in [true, false] {
        let (fixture, mut app, rx, base, drives) =
            isolated(&format!("tabs-hidden-copy-{duplicate}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        fs::write(fixture.0.join("wrong"), []).unwrap();
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.paint_rows(&mut app);
        host.click(&mut app, 1, 1);
        let id = app.window().active_tab().id();
        switch_away(&mut host, &mut app, false);
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        host.paint_rows(&mut app);
        let resume = app.details.pause_worker();
        app.details.queue_current_selection();
        host.click(&mut app, 0, 1);
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        resume.send(()).unwrap();
        let end = Instant::now() + STORE_WAIT;
        while app.tabs.has_hidden_worker() {
            assert!(Instant::now() < end);
            app.sync_tabs(&mut host, Instant::now(), false);
            std::thread::yield_now();
        }
        if duplicate {
            app.tab_command(&mut host, TabCommand::Duplicate(id));
        } else {
            app.tab_command(&mut host, TabCommand::Close(id));
            ctrl(&mut host, &mut app, KeyName::Char('t'), true);
        }
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        assert_eq!(app.details.selection().single(), Some(0));
        host.event(&mut app, enter());
        no_launch(app, calls);
    }
}

#[cfg(windows)]
#[test]
fn retired_interrupted_travel_requires_f5_on_both_sides_of_eviction() {
    for cold in [true, false] {
        let (fixture, mut app, rx, base, drives) = isolated(&format!("tabs-retired-travel-{cold}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
            panic!()
        };
        let child = base.join_segment("child");
        fs::write(fixture.0.join("child").join("same"), []).unwrap();
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        app.navigate(
            &mut host,
            Destination {
                folder: child.clone(),
                select: Some(mdfile_core::completion::FileTarget {
                    name: "same".into(),
                    hidden: false,
                }),
            },
        );
        switch_away(&mut host, &mut app, cold);
        app.places.fixture_update = mdfile_core::sidebar::DriveUpdate::disconnected(letter);
        app.route_message(&mut host, Msg::Places);
        if !cold {
            let at = app.window().next_eviction().unwrap();
            app.sync_tabs(&mut host, at, false);
        }
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        assert!(app.pane.as_ref().unwrap().active_read_id().is_none());
        assert!(
            matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Failed(e)
            if e.kind == mdfile_core::listing::ListingErrorKind::DriveChanged)
        );
        assert_eq!(app.address.base().as_folder(), Some(&child));
        host.event(&mut app, key(KeyName::F(5), Mods::default()));
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        assert!(app.details.selection().is_empty());
        host.event(&mut app, enter());
        no_launch(app, calls);
    }
}
