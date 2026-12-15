use super::*;
use mdfile_core::{completion::FileTarget, location::FolderPath};
use mdshared_ui::host::KeyPress;
use std::{fs, sync::mpsc};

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

#[cfg(windows)]
fn hidden_pending(label: &str) -> (Fixture, MdfileApp, FolderPath) {
    let (fixture, mut app, rx, base, _) = isolated(label);
    fs::create_dir(fixture.0.join("visible")).unwrap();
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
        app.history.retry(pane);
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
    let (_fixture, mut app, rx, base, drives) = isolated("disconnect");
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
