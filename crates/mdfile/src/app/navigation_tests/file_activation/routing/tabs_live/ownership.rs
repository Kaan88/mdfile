use super::*;

fn bounded(app: &mut MdfileApp) {
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
}

fn stream(host: &mut Host, app: &mut MdfileApp) {
    host.drain_until(app, |a| {
        a.pane
            .as_ref()
            .is_some_and(|p| p.is_provisional() && p.row_count() >= 16)
    });
    assert!(app.pane.as_ref().unwrap().is_provisional());
    host.paint_rows(app);
}

fn target(folder: FolderPath) -> Destination {
    Destination {
        folder,
        select: Some(mdfile_core::completion::FileTarget {
            name: "row00".into(),
            hidden: false,
        }),
    }
}

fn fill(path: &std::path::Path, count: usize) {
    for n in 0..count {
        fs::write(path.join(format!("row{n:02}")), []).unwrap();
    }
}

#[test]
fn retry_after_stream_takeover_cannot_resurrect_previous_selection_or_explicit_target() {
    for (switched, fresh) in [(true, false), (false, false), (true, true)] {
        let (fixture, mut app, _rx, base, drives) =
            isolated(&format!("tabs-retry-owner-{switched}-{fresh}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        fill(&fixture.0.join("child"), 60);
        let mut host = Host::new(&mut app);
        bounded(&mut app);
        app.navigate(&mut host, target(base.join_segment("child")));
        stream(&mut host, &mut app);
        if switched {
            host.click(&mut app, 0, 1);
            ctrl(&mut host, &mut app, KeyName::Char('t'), false);
            ctrl(&mut host, &mut app, KeyName::Tab, false);
            stream(&mut host, &mut app);
        }
        host.click(&mut app, 1, 1);
        assert_eq!(app.details.selection().single(), Some(1));
        let pane = app.pane.as_mut().unwrap();
        let update = pane.tick(Instant::now() + Duration::from_secs(16));
        assert!(matches!(pane.phase(), PanePhase::Failed(_)));
        app.pages.observe(pane);
        app.details.update(pane, update);
        app.resolve_selection();
        host.event(&mut app, key(KeyName::F(5), Mods::default()));
        let selected = fresh.then(|| {
            stream(&mut host, &mut app);
            host.click(&mut app, 2, 1);
            app.pane.as_ref().unwrap().path_at(2).unwrap()
        });
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        host.event(&mut app, enter());
        if let Some(expected) = selected {
            assert!(app.tabs.file_pending);
            assert_eq!(calls.recv_timeout(STORE_WAIT).unwrap(), expected);
        } else {
            assert!(!app.tabs.file_pending);
            assert!(app.details.selection().is_empty());
            no_launch(app, calls);
        }
    }
}

#[test]
fn closed_and_duplicated_streams_cannot_dispatch_an_old_committed_identity() {
    for action in ["duplicate", "close", "others", "right"] {
        let (fixture, mut app, _rx, base, drives) = isolated(&format!("tabs-stream-copy-{action}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        fill(&fixture.0.join("child"), 60);
        let child = base.join_segment("child");
        let mut host = Host::new(&mut app);
        let home = app.window().active_tab().id();
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        app.navigate(&mut host, folder(child.clone()));
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        host.click(&mut app, 0, 1);
        let id = app.window().active_tab().id();
        bounded(&mut app);
        app.navigate(&mut host, folder(child));
        stream(&mut host, &mut app);
        let row = usize::from(app.pane.as_ref().unwrap().row(0).unwrap().name == "row00");
        host.click(&mut app, row, 1);
        assert_eq!(app.details.selection().single(), Some(row));
        match action {
            "duplicate" => app.tab_command(&mut host, TabCommand::Duplicate(id)),
            "others" => app.tab_command(&mut host, TabCommand::CloseOthers(home)),
            "right" => app.tab_command(&mut host, TabCommand::CloseRight(home)),
            _ => ctrl(&mut host, &mut app, KeyName::Char('w'), false),
        }
        if action != "duplicate" {
            ctrl(&mut host, &mut app, KeyName::Char('t'), true);
        }
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        host.event(&mut app, enter());
        assert!(!app.tabs.file_pending, "{action}");
        assert!(app.details.selection().is_empty());
        assert!(app.details_disarmed);
        no_launch(app, calls);
    }
}

#[test]
fn dropped_stream_navigation_stays_disarmed_through_final_sort() {
    for sidebar in [false, true] {
        let (fixture, mut app, _, base, _) = isolated(&format!("stream-drop-{sidebar}"));
        let calls = fake(&mut app);
        fill(&fixture.0.join("child"), 80);
        let mut host = Host::new(&mut app);
        bounded(&mut app);
        app.navigate(&mut host, folder(base.join_segment("child")));
        stream(&mut host, &mut app);
        host.click(&mut app, 0, 1);
        let selected = app.pane.as_ref().unwrap().path_at(0).unwrap();
        assert_eq!(app.details.activation_row(), Some(0));
        assert!(!app.details_disarmed);
        if sidebar {
            ctrl(&mut host, &mut app, KeyName::Char('b'), false);
        } else {
            host.size.0 = 1140.;
            host.event(&mut app, Event::Resize { w: 1140., h: 800. });
        }
        title_only(&mut app, &mut host);
        assert!(matches!(
            app.pane.as_ref().unwrap().phase(),
            PanePhase::Streaming { .. }
        ));
        host.event(&mut app, key(KeyName::Down, Mods::default()));
        host.drain_until(&mut app, ready);
        host.paint_rows(&mut app);
        let pane = app.pane.as_ref().unwrap();
        assert_eq!(
            pane.path_at(app.details.activation_row().unwrap()),
            Some(selected)
        );
        host.event(&mut app, enter());
        assert!(!app.tabs.file_pending, "sidebar={sidebar}");
        assert!(app.details_disarmed);
        host.event(&mut app, key(KeyName::End, Mods::default()));
        host.event(&mut app, enter());
        assert_eq!(
            calls.recv_timeout(STORE_WAIT).unwrap(),
            fixture.0.join("child/row79")
        );
        no_launch(app, calls);
    }
}

#[test]
fn streamed_table_selection_seeds_first_grid_frame_after_sort() {
    let (fixture, mut app, _, base, _) = isolated("grid-stream-anchor");
    let calls = fake(&mut app);
    fill(&fixture.0.join("child"), 240);
    let mut host = Host::new(&mut app);
    host.size.1 = 240.;
    bounded(&mut app);
    app.details.set_view(View::Grid);
    let child = base.join_segment("child");
    app.navigate(&mut host, target(child.clone()));
    host.drain_until(&mut app, |a| a.pane.as_ref().unwrap().row_count() >= 120);
    assert!(app.pane.as_ref().unwrap().is_provisional());
    host.paint_rows(&mut app);
    host.event(&mut app, Event::PointerMove { x: 450., y: 150. });
    host.event(
        &mut app,
        Event::Wheel {
            dx: 0.,
            dy: -2240.,
            precise: false,
        },
    );
    host.paint_rows(&mut app);
    let pane = app.pane.as_ref().unwrap();
    let tab = Tab {
        folder: child,
        view: View::Grid,
        sort: pane.sort(),
    };
    let before = app.details.tab_state(pane, tab.clone()).scroll;
    assert_eq!(before.top.as_deref(), Some(pane.row(80).unwrap().name));
    host.click(&mut app, 0, 1);
    assert_eq!(app.details.activation_row(), Some(80));
    assert!(app.details.stream_scroll.is_none());
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    let after = app.details.tab_state(app.pane.as_ref().unwrap(), tab);
    assert_eq!(after.selection.cursor, before.top);
    assert_eq!(after.scroll.top, before.top);
    no_launch(app, calls);
}

#[cfg(windows)]
fn pending_grid(
    label: &str,
    check: impl FnOnce(&mut Host, &mut MdfileApp, Tab, mdfile_core::state::ScrollState),
) {
    pending_reveal(label, View::Grid, check);
}

#[cfg(windows)]
fn pending_reveal(
    label: &str,
    view: View,
    check: impl FnOnce(&mut Host, &mut MdfileApp, Tab, mdfile_core::state::ScrollState),
) {
    let (fixture, mut app, rx, base, _) = isolated(label);
    let calls = fake(&mut app);
    fill(&fixture.0, 160);
    let child = base.join_segment("child");
    let attrib = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/attrib.exe");
    assert!(
        std::process::Command::new(attrib)
            .arg("+H")
            .arg(child.to_path_buf())
            .status()
            .unwrap()
            .success()
    );
    app.begin_navigation(folder(child), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.size.1 = 240.;
    bounded(&mut app);
    app.control(&mut host, Control::Up);
    stream(&mut host, &mut app);
    host.event(&mut app, Event::PointerMove { x: 450., y: 150. });
    host.event(
        &mut app,
        Event::Wheel {
            dx: 0.,
            dy: -120.,
            precise: false,
        },
    );
    let pane = app.pane.as_ref().unwrap();
    let mut tab = Tab {
        folder: base,
        view: View::Details,
        sort: pane.sort(),
    };
    let before = app.details.tab_state(pane, tab.clone()).scroll;
    assert_eq!(before.offset, 8.);
    host.drain_until(&mut app, ready);
    assert!(app.hidden_reveal.is_some() && app.details.stream_scroll.is_some());
    host.paint_rows(&mut app);
    if view == View::Grid {
        ctrl(&mut host, &mut app, KeyName::Char('2'), true);
    }
    assert_eq!(app.details.view(), view);
    tab.view = view;
    check(&mut host, &mut app, tab, before);
    no_launch(app, calls);
}

#[test]
#[cfg(windows)]
fn details_wheel_replaces_stream_anchor_during_hidden_reveal() {
    pending_reveal(
        "details-hidden-wheel",
        View::Details,
        |host, app, tab, before| {
            host.event(app, Event::PointerMove { x: 450., y: 150. });
            host.event(
                app,
                Event::Wheel {
                    dx: 0.,
                    dy: -420.,
                    precise: false,
                },
            );
            let wanted = app
                .details
                .tab_state(app.pane.as_ref().unwrap(), tab.clone())
                .scroll;
            assert_ne!(wanted.top, before.top);
            host.drain_until(app, |a| a.hidden_reveal.is_none());
            host.paint_rows(app);
            let after = app.details.tab_state(app.pane.as_ref().unwrap(), tab);
            assert_eq!(after.selection.cursor.as_deref(), Some("child".as_ref()));
            assert_eq!(after.scroll.top, wanted.top);
            assert_eq!(after.scroll.offset, wanted.offset);
        },
    );
}

#[test]
#[cfg(windows)]
fn deferred_stream_wheel_converts_details_pixels_to_grid_by_name() {
    pending_grid("grid-hidden-wheel", |host, app, tab, before| {
        host.click(app, 0, 1); // rejected before the Grid frame
        host.paint_rows(app);
        #[cfg(feature = "a11y")]
        {
            use accesskit::{Action, ActionRequest, TreeId};
            let target_node = tabs_a11y::painted_target(host, app, "row00");
            host.event(
                app,
                Event::Action(ActionRequest {
                    target_node,
                    action: Action::ScrollIntoView,
                    target_tree: TreeId::ROOT,
                    data: None,
                }),
            );
        }
        host.event(app, Event::PointerMove { x: 450., y: 150. });
        for dy in [0., 120.] {
            host.event(
                app,
                Event::Wheel {
                    dx: 0.,
                    dy,
                    precise: false,
                },
            );
        }
        host.event(app, key(KeyName::F(2), Mods::default()));
        assert!(app.details.stream_scroll.is_some());
        host.drain_until(app, |a| a.hidden_reveal.is_none());
        host.paint_rows(app);
        let after = app.details.tab_state(app.pane.as_ref().unwrap(), tab);
        assert_eq!(after.selection.cursor.as_deref(), Some("child".as_ref()));
        assert_eq!(after.scroll.top, before.top);
        assert_eq!(after.scroll.offset, 0.);
    });
}

#[test]
#[cfg(windows)]
fn grid_selection_supersedes_deferred_stream_scroll() {
    for pointer in [false, true] {
        pending_grid(&format!("grid-takeover-{pointer}"), |host, app, tab, _| {
            host.paint_rows(app);
            if pointer {
                host.click(app, 0, 1);
            } else {
                host.event(app, key(KeyName::End, Mods::default()));
            }
            let expected = app
                .details
                .tab_state(app.pane.as_ref().unwrap(), tab.clone());
            assert!(expected.selection.cursor.is_some());
            assert!(app.details.stream_scroll.is_none());
            host.drain_until(app, |a| a.hidden_reveal.is_none());
            host.paint_rows(app);
            let after = app.details.tab_state(app.pane.as_ref().unwrap(), tab);
            assert_eq!(after.selection.cursor, expected.selection.cursor);
            assert_eq!(after.scroll.top, expected.scroll.top);
        });
    }
}

#[test]
#[cfg(windows)]
fn grid_wheel_replaces_deferred_stream_scroll_without_cancelling_reveal() {
    for zoom in [false, true] {
        pending_grid(&format!("grid-wheel-owner-{zoom}"), |host, app, tab, _| {
            host.paint_rows(app);
            host.event(app, Event::PointerMove { x: 450., y: 150. });
            host.mods.ctrl = zoom;
            app.route_event(
                host,
                &Event::Wheel {
                    dx: 0.,
                    dy: -480.,
                    precise: false,
                },
            );
            let expected = app
                .details
                .tab_state(app.pane.as_ref().unwrap(), tab.clone())
                .scroll;
            host.drain_until(app, |a| a.hidden_reveal.is_none());
            host.paint_rows(app);
            let after = app.details.tab_state(app.pane.as_ref().unwrap(), tab);
            assert_eq!(after.selection.cursor.as_deref(), Some("child".as_ref()));
            assert_eq!(after.scroll.top, expected.top);
            assert_eq!(after.scroll.offset, expected.offset);
        });
    }
}

#[test]
#[cfg(all(windows, feature = "a11y"))]
fn grid_accessibility_supersedes_deferred_stream_scroll() {
    use accesskit::{Action, ActionRequest, TreeId};
    for action in [Action::ScrollIntoView, Action::Focus, Action::Click] {
        pending_grid(&format!("grid-action-{action:?}"), |host, app, tab, _| {
            host.size.1 = 370.;
            let target_node = tabs_a11y::painted_target(host, app, "row09");
            host.event(
                app,
                Event::Action(ActionRequest {
                    target_node,
                    action,
                    target_tree: TreeId::ROOT,
                    data: None,
                }),
            );
            let expected = app
                .details
                .tab_state(app.pane.as_ref().unwrap(), tab.clone());
            assert!(expected.scroll.vertical > 0.);
            host.drain_until(app, |a| a.hidden_reveal.is_none());
            host.paint_rows(app);
            let after = app.details.tab_state(app.pane.as_ref().unwrap(), tab);
            if action == Action::ScrollIntoView {
                assert_eq!(after.selection.cursor.as_deref(), Some("child".as_ref()));
            } else {
                assert_eq!(after.selection.cursor.as_deref(), Some("row09".as_ref()));
            }
            assert_eq!(after.scroll.offset, expected.scroll.offset);
            assert_eq!(after.scroll.top, expected.scroll.top);
        });
    }
}

#[test]
fn wheel_only_stream_restores_anchor_without_suppressing_target() {
    for explicit in [false, true] {
        let (fixture, mut app, _rx, base, drives) = isolated(&format!("tabs-wheel-{explicit}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        let dir = fixture.0.join("child");
        fill(&dir, 80);
        let mut host = Host::new(&mut app);
        host.size.1 = 240.;
        bounded(&mut app);
        let child = base.join_segment("child");
        app.navigate(
            &mut host,
            if explicit {
                target(child.clone())
            } else {
                folder(child.clone())
            },
        );
        stream(&mut host, &mut app);
        host.event(&mut app, Event::PointerMove { x: 450., y: 150. });
        host.event(
            &mut app,
            Event::Wheel {
                dx: 0.,
                dy: -120.,
                precise: false,
            },
        );
        let pane = app.pane.as_ref().unwrap();
        let tab = Tab {
            folder: child,
            view: View::Details,
            sort: pane.sort(),
        };
        let before = app.details.tab_state(pane, tab.clone()).scroll;
        assert!(before.vertical > 0.);
        for expire in [true, false] {
            ctrl(&mut host, &mut app, KeyName::Char('t'), false);
            if expire {
                app.sync_tabs(&mut host, app.window().next_eviction().unwrap(), false);
                for n in 0..8 {
                    fs::write(dir.join(format!("added{n}")), []).unwrap();
                    fs::write(dir.join(format!("zzz{n}")), []).unwrap();
                }
            }
            ctrl(&mut host, &mut app, KeyName::Tab, false);
        }
        host.drain_until(&mut app, ready);
        let pane = app.pane.as_ref().unwrap();
        let after = app.details.tab_state(pane, tab);
        assert_eq!(after.scroll.top, before.top);
        assert_eq!(after.scroll.offset, before.offset);
        assert_eq!(after.selection.selected.len(), usize::from(explicit));
        if explicit {
            assert_eq!(after.selection.selected[0], "row00");
        }
        no_launch(app, calls);
    }
}

#[test]
fn large_stream_keeps_names_while_departed_visit_is_still_packing() {
    let (fixture, mut app, rx, base, drives) = isolated("tabs-packing");
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    fill(&fixture.0, 270);
    fill(&fixture.0.join("child"), 310);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    assert!(app.details.selection().len() > 256);
    let resume = app.details.pause_worker();
    bounded(&mut app);
    app.navigate(&mut host, folder(base.join_segment("child")));
    host.drain_until(&mut app, |a| {
        a.pane
            .as_ref()
            .is_some_and(|p| p.is_provisional() && p.row_count() >= 260)
    });
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    let count = app.details.selection().len();
    assert!(count > 256 && count < 310);
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    host.drain_until(&mut app, ready);
    // The receiver moves from the history slot to the queued restore before
    // either pack has started. Dropping the slot must not cancel that job.
    assert!(app.details.pending());
    resume.send(()).unwrap();
    let end = Instant::now() + STORE_WAIT;
    while app.details.blocks_listing() {
        assert!(Instant::now() < end);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    assert_eq!(app.details.selection().len(), count);
    no_launch(app, calls);
}

#[cfg(windows)]
fn replace(app: &mut MdfileApp, host: &mut Host, base: &FolderPath) {
    let mdfile_core::location::PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    app.places.fixture_update = mdfile_core::sidebar::DriveUpdate::disconnected(letter);
    app.route_message(host, Msg::Places);
}

#[test]
fn repeated_stream_packing_keeps_latest_names_and_the_departed_visit() {
    let (fixture, mut app, rx, base, drives) = isolated("tabs-pack-replace");
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    fill(&fixture.0, 270);
    fill(&fixture.0.join("child"), 510);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    let previous = app.details.selection().len();
    assert!(previous > 256);
    let resume = app.details.pause_worker();
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(16)
            .with_max_pending_batches(1),
    );
    app.navigate(&mut host, folder(base.join_segment("child")));
    let names = |app: &MdfileApp| {
        let pane = app.pane.as_ref().unwrap();
        app.details
            .selection()
            .iter()
            .map(|i| pane.row(i).unwrap().name.to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let mut latest = Default::default();
    // More switches than FIFO slots, with both the original history pack
    // and every provisional selection waiting behind the same worker gate.
    for n in 0..12 {
        let target = 16 * (17 + n);
        let end = Instant::now() + STORE_WAIT;
        while !app
            .pane
            .as_ref()
            .is_some_and(|p| p.is_provisional() && p.row_count() >= target)
        {
            assert!(Instant::now() < end);
            app.route_message(&mut host, Msg::Listing);
            std::thread::yield_now();
        }
        host.paint_rows(&mut app);
        ctrl(&mut host, &mut app, KeyName::Char('a'), false);
        latest = names(&app);
        assert_eq!(latest.len(), app.pane.as_ref().unwrap().row_count());
        assert!((target..510).contains(&latest.len()));
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        ctrl(&mut host, &mut app, KeyName::Tab, false);
    }
    host.drain_until(&mut app, ready);
    resume.send(()).unwrap();
    let settle = |app: &mut MdfileApp, host: &mut Host| {
        let end = Instant::now() + STORE_WAIT;
        while app.details.blocks_listing() {
            assert!(Instant::now() < end);
            app.schedule_details(host);
            std::thread::yield_now();
        }
    };
    settle(&mut app, &mut host);
    assert_eq!(app.details.selection().len(), latest.len());
    assert_eq!(names(&app), latest);
    host.paint_rows(&mut app);
    host.event(&mut app, key(KeyName::Backspace, Mods::default()));
    host.drain_until(&mut app, ready);
    settle(&mut app, &mut host);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert_eq!(app.details.selection().len(), previous);
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn retired_origin_cannot_be_read_after_unrelated_failure_is_evicted() {
    for expire_first in [false, true] {
        let (_fixture, mut app, rx, base, drives) =
            isolated(&format!("tabs-retired-origin-{expire_first}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        // A cached failure on a different root never starts a network reader.
        let other = FolderPath::new(
            mdfile_core::location::PathRoot::unc("blocked", "test"),
            vec![],
        );
        app.pane
            .as_ref()
            .unwrap()
            .reachability()
            .record_timeout_server(&mdfile_core::net::ServerKey::unc("blocked"), Instant::now());
        app.navigate(&mut host, folder(other));
        assert!(
            matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Failed(e) if e.cached_failure)
        );
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        if !expire_first {
            replace(&mut app, &mut host, &base);
        }
        app.sync_tabs(&mut host, app.window().next_eviction().unwrap(), false);
        if expire_first {
            replace(&mut app, &mut host, &base);
        }
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        assert_eq!(app.address.base().as_folder(), Some(&base));
        let pane = app.pane.as_ref().unwrap();
        assert!(pane.active_read_id().is_none());
        assert!(matches!(pane.phase(), PanePhase::Failed(e)
            if e.kind == mdfile_core::listing::ListingErrorKind::DriveChanged));
        host.event(&mut app, key(KeyName::F(5), Mods::default()));
        host.drain_until(&mut app, ready);
        assert_eq!(app.history.origin(), Some(0));
        no_launch(app, calls);
    }
}

#[cfg(windows)]
#[test]
fn retired_failed_new_visit_must_not_overwrite_its_origin_slot() {
    for expire in [false, true] {
        let (fixture, mut app, rx, base, drives) = isolated(&format!("tabs-retire-slot-{expire}"));
        app.state.process.caches.net = NetServices::with_classifier(drives);
        let calls = fake(&mut app);
        app.begin_navigation(folder(base.clone()), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        let missing = base.join_segment("missing");
        app.navigate(&mut host, folder(missing.clone()));
        host.drain_until(&mut app, |a| {
            matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Failed(_))
        });
        ctrl(&mut host, &mut app, KeyName::Char('t'), false);
        if expire {
            app.sync_tabs(&mut host, app.window().next_eviction().unwrap(), false);
        }
        replace(&mut app, &mut host, &base);
        fs::create_dir(fixture.0.join("missing")).unwrap();
        ctrl(&mut host, &mut app, KeyName::Tab, false);
        host.event(&mut app, key(KeyName::F(5), Mods::default()));
        host.drain_until(&mut app, ready);
        assert_eq!(
            app.history
                .destination(app.history.origin().unwrap())
                .folder,
            missing
        );
        assert!(app.enabled(Control::Back));
        host.event(&mut app, key(KeyName::Backspace, Mods::default()));
        host.drain_until(&mut app, ready);
        assert_eq!(app.address.base().as_folder(), Some(&base));
        no_launch(app, calls);
    }
}

#[cfg(windows)]
#[test]
fn retired_lazy_background_waits_for_explicit_reopen() {
    let (_fixture, mut app, rx, base, drives) = isolated("tabs-retire-lazy");
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    app.tab_command(
        &mut host,
        TabCommand::Background(base.join_segment("child")),
    );
    replace(&mut app, &mut host, &base);
    ctrl(&mut host, &mut app, KeyName::Tab, false);
    assert!(app.pane.as_ref().unwrap().active_read_id().is_none());
    assert!(
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Failed(e)
        if e.kind == mdfile_core::listing::ListingErrorKind::DriveChanged)
    );
    host.event(&mut app, key(KeyName::F(5), Mods::default()));
    host.drain_until(&mut app, ready);
    no_launch(app, calls);
}
