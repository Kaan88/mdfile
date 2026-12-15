use super::*;

#[cfg(windows)]
#[test]
fn closed_tab_forgets_same_named_replacement() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-closed-drive");
    let calls = fake(&mut app);
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    let file = fixture.0.join("alpha");
    fs::write(&file, []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 1, 1);
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    ctrl(&mut host, &mut app, KeyName::Char('w'), false);
    fs::remove_file(&file).unwrap();
    fs::write(&file, b"replacement").unwrap();
    app.places.fixture_update = mdfile_core::sidebar::DriveUpdate::disconnected(letter);
    app.route_message(&mut host, Msg::Places);
    ctrl(&mut host, &mut app, KeyName::Char('t'), true);
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    assert!(app.details.selection().is_empty());
    no_launch(app, calls);
}

#[test]
fn modal_owners_block_tab_shortcuts_including_last_close() {
    for history in [true, false] {
        let (_fixture, mut app, rx, base, _) = isolated(&format!("tabs-modal-{history}"));
        let calls = fake(&mut app);
        app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
        finish(&mut app, &rx);
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.paint_rows(&mut app);
        if history {
            app.open_history(&mut host);
            assert!(app.history_menu.is_some());
        } else {
            host.edit_address(&mut app);
            host.event(
                &mut app,
                Event::MenuKey {
                    mods: Mods::default(),
                    repeat: false,
                },
            );
            app.address.render_test();
            assert!(app.address.modal_popup());
        }
        ctrl(&mut host, &mut app, KeyName::Char('w'), false);
        assert!(!host.closing);
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        assert_eq!(app.window().tabs().len(), 1);
        let old = app.window().active_tab().id();
        app.tab_command(&mut host, TabCommand::Background(base));
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        assert_eq!(app.window().active_tab().id(), old);
        no_launch(app, calls);
    }
}

#[test]
fn lost_focus_cannot_be_rearmed_by_switch_eviction_duplicate_or_reopen() {
    for mode in ["park", "evict", "duplicate", "reopen"] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("tabs-owner-{mode}"));
        let calls = fake(&mut app);
        fs::write(fixture.0.join("alpha"), []).unwrap();
        app.begin_navigation(folder(base), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.paint_rows(&mut app);
        host.click(&mut app, 1, 1);
        host.event(&mut app, traversal(KeyName::F(6), true));
        host.size = (699., 800.);
        host.event(&mut app, Event::Resize { w: 699., h: 800. });
        assert!(app.details_disarmed);
        let id = app.window().active_tab().id();
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        match mode {
            "duplicate" => app.tab_command(&mut host, TabCommand::Duplicate(id)),
            "reopen" => {
                app.tab_command(&mut host, TabCommand::Close(id));
                ctrl(&mut host, &mut app, KeyName::Char('t'), true);
            }
            _ => {
                if mode == "evict" {
                    let deadline = app.window().next_eviction().unwrap();
                    app.sync_tabs(&mut host, deadline, false);
                }
                ctrl(&mut host, &mut app, KeyName::Tab, false);
            }
        }
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        assert_eq!(app.details.selection().single(), Some(1));
        assert!(app.details_disarmed, "{mode}");
        host.event(&mut app, enter());
        assert!(!app.tabs.file_pending, "{mode}");
        no_launch(app, calls);
    }
}

#[test]
fn completed_selection_survives_paused_remap_at_switch_and_expiry() {
    for expire in [false, true] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("tabs-replay-{expire}"));
        let calls = fake(&mut app);
        for i in 0..300 {
            fs::write(fixture.0.join(format!("row{i}")), []).unwrap();
        }
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.paint_rows(&mut app);
        host.click(&mut app, 1, 1);
        let resume = app.details.pause_worker();
        app.details.queue_current_selection();
        host.click(&mut app, 0, 1);
        host.event(&mut app, enter());
        if expire {
            ctrl(&mut host, &mut app, KeyName::Char('a'), false);
        }
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        let mut now = app.window().next_eviction().unwrap();
        if expire {
            app.sync_tabs(&mut host, now, false);
            assert!(app.window().tabs()[0].is_resident());
        }
        resume.send(()).unwrap();
        let end = Instant::now() + STORE_WAIT;
        while expire && app.window().tabs()[0].is_resident() {
            assert!(Instant::now() < end);
            now += Duration::from_millis(20);
            app.sync_tabs(&mut host, now, false);
            std::thread::yield_now();
        }
        while expire && app.tabs.has_hidden_worker() {
            assert!(Instant::now() < end);
            now += Duration::from_millis(20);
            app.sync_tabs(&mut host, now, false);
            std::thread::yield_now();
        }
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        host.drain_until(&mut app, ready);
        while app.details.blocks_listing() {
            assert!(Instant::now() < end);
            app.schedule_details(&mut host);
            std::thread::yield_now();
        }
        assert_eq!(app.address.base().as_folder(), Some(&base));
        assert_eq!(app.details.selection().len(), if expire { 301 } else { 1 });
        assert!(app.details.selection().contains(0));
        no_launch(app, calls);
    }
}

#[test]
fn switching_stops_backpressured_stream_before_restarting_explicit_target() {
    let (fixture, mut app, rx, base, _) = isolated("tabs-stream");
    let calls = fake(&mut app);
    let child = base.join_segment("child");
    for i in 0..30 {
        fs::write(fixture.0.join("child").join(format!("row{i}")), []).unwrap();
    }
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    app.navigate(
        &mut host,
        Destination {
            folder: child.clone(),
            select: Some(mdfile_core::completion::FileTarget {
                name: "row17".into(),
                hidden: false,
            }),
        },
    );
    host.drain_until(&mut app, |app| app.pane.as_ref().unwrap().is_provisional());
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    assert!(!app.tabs.has_hidden_read());
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    ctrl(&mut host, &mut app, KeyName::Tab, true);
    host.drain_until(&mut app, ready);
    assert_eq!(app.address.base().as_folder(), Some(&child));
    let row = app.details.selection().single().unwrap();
    assert_eq!(app.pane.as_ref().unwrap().row(row).unwrap().name, "row17");
    assert!(app.enabled(Control::Back));
    no_launch(app, calls);
}

#[test]
fn switching_restarts_pending_destination_and_back_after_eviction() {
    for expire in [false, true] {
        let (fixture, mut app, rx, base, _) = isolated(&format!("tabs-restart-{expire}"));
        let calls = fake(&mut app);
        let child = base.join_segment("child");
        fs::write(fixture.0.join("child").join("select-me"), []).unwrap();
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        host.paint_rows(&mut app);
        host.click(&mut app, 0, 1);
        app.navigate(
            &mut host,
            Destination {
                folder: child.clone(),
                select: Some(mdfile_core::completion::FileTarget {
                    name: "select-me".into(),
                    hidden: false,
                }),
            },
        );
        for back in [false, true] {
            let generation = app.pane.as_ref().unwrap().generation();
            assert!(app.pane.as_ref().unwrap().phase().is_loading());
            ctrl(&mut host, &mut app, KeyName::Char('t'), false);
            if expire {
                let deadline = app.window().next_eviction().unwrap();
                app.sync_tabs(&mut host, deadline, false);
            }
            ctrl(&mut host, &mut app, KeyName::Tab, false);
            if !expire {
                assert_ne!(app.pane.as_ref().unwrap().generation(), generation);
            }
            host.drain_until(&mut app, ready);
            assert_eq!(
                app.address.base().as_folder(),
                Some(if back { &base } else { &child })
            );
            assert_eq!(app.details.selection().single(), Some(0));
            assert_eq!(app.enabled(Control::Forward), back);
            if !back {
                host.event(&mut app, key(KeyName::Backspace, Mods::default()));
            }
        }
        no_launch(app, calls);
    }
}
