use super::*;
mod ownership;
mod reconcile;
use mdfile_core::session::{Store, Tab, View};
use mdshared_ui::{cursor::Cursor, gfx::Gfx, textfield::Preedit};

struct Host {
    size: (f32, f32),
    #[cfg(feature = "a11y")]
    tree: a11y::Tree,
    gfx: Gfx,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    mods: Mods,
    focused: bool,
    ime_clears: usize,
}

impl InputHost for Host {
    #[cfg(feature = "a11y")]
    fn accessibility_accepts(&self, node: accesskit::NodeId) -> bool {
        self.tree.accepts(node)
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn size(&self) -> (f32, f32) {
        self.size
    }
    fn focused(&self) -> bool {
        self.focused
    }
    fn mods(&self) -> Mods {
        self.mods
    }
    fn sender(&self) -> impl FnOnce(Msg) + Send + 'static {
        let tx = self.tx.clone();
        move |msg| {
            let _ = tx.send(msg);
        }
    }
    fn address_input(&mut self, address: &mut AddressBar, event: &Event) -> (bool, Option<Action>) {
        let (taken, _, action) = address.route(&mut self.gfx, 1., self.mods, event, Instant::now());
        (taken, action)
    }
    fn schedule_address(&mut self, _: &AddressBar) {}
    fn request_redraw(&mut self, _: Rect) {}
    fn request_redraw_all(&mut self) {}
    fn cancel_ime_composition(&mut self) {}
    fn clear_ime_focus(&mut self) {
        self.ime_clears += 1;
    }
    fn set_cursor(&mut self, _: Cursor) {}
    fn set_dark(&mut self, _: bool) {}
    fn timer_at(&mut self, _: &str, _: Instant) {}
    fn cancel_timer(&mut self, _: &str) {}
}

impl Host {
    #[cfg(feature = "a11y")]
    fn frame(app: &MdfileApp) -> a11y::Tree {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "Files", 1.);
        tree.end(focus);
        tree
    }

    fn new(app: &mut MdfileApp) -> Self {
        app.post_first_frame_started = true;
        let (tx, rx) = mpsc::channel();
        let sender = tx.clone();
        app.address.start(move || {
            let _ = sender.send(Msg::Address);
        });
        Self {
            size: (1280., 800.),
            #[cfg(feature = "a11y")]
            tree: Self::frame(app),
            gfx: Gfx::new(),
            tx,
            rx,
            mods: Mods::default(),
            focused: true,
            ime_clears: 0,
        }
    }

    fn event(&mut self, app: &mut MdfileApp, event: Event) {
        self.mods = match &event {
            Event::Key(k) => k.mods,
            _ => Mods::default(),
        };
        if let Event::Focus(focused) = event {
            self.focused = focused;
        }
        app.route_event(self, &event);
    }

    fn click(&mut self, app: &mut MdfileApp, row: usize, clicks: u32) {
        let (x, y, button) = (530., 130. + 28. * row as f32, Button::Left);
        self.event(
            app,
            Event::Press {
                x,
                y,
                button,
                clicks,
            },
        );
        self.event(app, Event::Release { x, y, button });
    }

    fn drain_until(&mut self, app: &mut MdfileApp, done: impl Fn(&MdfileApp) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done(app) {
            assert!(
                Instant::now() < end,
                "{:?}",
                app.pane.as_ref().unwrap().phase()
            );
            app.route_message(self, Msg::Listing);
            std::thread::yield_now();
        }
    }

    fn failed_open(&mut self, app: &mut MdfileApp) {
        let msg = self.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(msg, Msg::FileOpen(_)));
        app.route_message(self, msg);
        assert!(app.toast.as_deref().unwrap().contains("Could not open"));
    }

    fn edit_address(&mut self, app: &mut MdfileApp) {
        self.event(
            app,
            key(
                KeyName::Char('l'),
                Mods {
                    ctrl: true,
                    ..Default::default()
                },
            ),
        );
        assert!(app.address.active());
        let mut image = mdshared_text::Bitmap::new(1280, 800);
        let mut painter = Painter::new(&mut image, &mut self.gfx, 1.);
        app.address.draw(
            &mut painter,
            &LIGHT,
            app.skin,
            Rect::new(0., 0., 1280., 800.),
            true,
        );
    }

    fn submit(&mut self, app: &mut MdfileApp, path: PathBuf) {
        self.edit_address(app);
        self.event(
            app,
            Event::Text(path.into_os_string().into_string().unwrap()),
        );
        self.event(app, enter());
        let message = self.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(message, Msg::Address));
        app.route_message(self, message);
        assert!(!app.address.active());
        assert_eq!(app.select_name.as_deref(), Some("alpha"));
    }
}

fn preedit() -> Event {
    Event::Preedit(Preedit::new("かな".into(), None))
}

#[test]
fn scale_keeps_history_in_charge_of_enter() {
    let (fixture, mut app, rx, base, _) = isolated("scale-history");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    let child = base.join_segment("child");
    app.begin_navigation(folder(child.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    app.open_history(&mut host);
    assert!(app.history_menu.is_some());
    host.event(&mut app, Event::Scale(1.5));
    host.event(
        &mut app,
        Event::PressLost {
            button: Button::Left,
        },
    );
    host.event(&mut app, enter());
    let destination = app.address.base().as_folder().cloned();
    no_launch(app, calls);
    assert_eq!(destination, Some(child));
}

#[test]
fn sidebar_reflow_rejects_an_already_extracted_double_click() {
    let (fixture, mut app, rx, base, _) = isolated("sidebar-reflow");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    assert!(click(&mut app, 1, 1).is_none());
    let intent = click(&mut app, 1, 2).unwrap();
    app.details.reserve((1280., 800.), 0., 2);
    assert_eq!(app.details.activation_row(), Some(1));
    app.activate_file(intent, true, |_| {}).unwrap();
    no_launch(app, calls);
}

#[test]
fn sidebar_and_address_own_enter_even_with_a_selected_file() {
    let (fixture, mut app, rx, base, _) = isolated("sidebar-activation");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    let stale = input(&mut app, enter()).unwrap();
    host.edit_address(&mut app);
    host.event(&mut app, Event::ImeEnabled);
    host.event(&mut app, preedit());
    host.event(&mut app, enter());
    assert_eq!(app.region(), Region::Address);
    let before = host.ime_clears;
    host.event(&mut app, traversal(KeyName::F(6), false));
    assert_eq!(host.ime_clears, before + 1);
    assert_eq!(app.region(), Region::Sidebar);
    app.activate_file(stale, true, host.sender()).unwrap();
    host.event(&mut app, Event::ImeDisabled);
    host.event(&mut app, Event::Scale(1.25));
    host.event(
        &mut app,
        Event::PressLost {
            button: Button::Left,
        },
    );
    host.event(&mut app, enter()); // Toggle the section, not the file.
    assert_eq!(app.region(), Region::Sidebar);
    assert_eq!(app.details.activation_row(), Some(1));
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn published_replacement_beats_enter_and_invalidates_pending_remap_and_recovery() {
    retire_during_recovery("retire-activation", false);
}

#[cfg(windows)]
#[test]
fn replacement_published_during_ready_poll_precedes_session_commit() {
    retire_during_recovery("retire-during-poll", true);
}

#[cfg(windows)]
fn retire_during_recovery(label: &str, during_poll: bool) {
    use mdfile_core::{location::PathRoot, net::DriveRemote, sidebar::DriveUpdate};
    let (fixture, mut app, rx, base, drives) = isolated(label);
    let PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    let child = base.join_segment("child");
    let dir = fixture.0.with_extension("state");
    fs::create_dir(&dir).unwrap();
    let state = Fixture(dir);
    *app.session.test_store() = Some(open_store(&state));
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    host.click(&mut app, 1, 1);
    let stale = input(&mut app, enter()).unwrap();
    app.places.fixture_update = DriveUpdate::disconnected(letter);
    host.event(&mut app, enter());
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Failed(_)
    ));
    assert!(app.details.selection().is_empty());
    // An explicit reopen can reuse the path and name, not the old intent.
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    host.click(&mut app, 1, 1);
    app.activate_file(stale, true, host.sender()).unwrap();
    app.begin_navigation(folder(child.clone()), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Up);
    let pane = app.pane.as_mut().unwrap();
    let end = Instant::now() + STORE_WAIT;
    while pane.phase().is_loading() {
        assert!(Instant::now() < end);
        let update = pane.poll(Instant::now());
        app.details.update(pane, update);
        std::thread::yield_now();
    }
    drives.set_remote_unknown(letter);
    let lost = pane.handle_watch_report(
        pane.generation(),
        vec![mdshared_app::dirwatch::Signal::Lost],
        Instant::now(),
    );
    app.details.update(pane, lost);
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    app.layout_content(host.size());
    app.resolve_selection();
    drives.set_drive(letter, DriveRemote::Local);
    app.pane.as_mut().unwrap().refresh_visible(Instant::now());
    if during_poll {
        app.places.fixture_on_ready = DriveUpdate::disconnected(letter);
        host.drain_until(&mut app, |a| a.places.fixture_on_ready.is_none());
        assert!(matches!(
            app.pane.as_ref().unwrap().phase(),
            PanePhase::Failed(_)
        ));
    } else {
        let release = app.details.pause_worker();
        app.details.queue_current_selection();
        assert!(app.details.pending());
        app.places.fixture_update = DriveUpdate::disconnected(letter);
        host.event(&mut app, enter());
        release.send(()).unwrap();
    }
    app.route_message(&mut host, Msg::Listing);
    app.schedule_details(&mut host);
    assert!(!app.details.pending());
    assert!(app.details.selection().is_empty());
    assert!(app.history.origin().is_none());
    app.session
        .test_store()
        .take()
        .unwrap()
        .shutdown(STORE_WAIT)
        .unwrap();
    no_launch(app, calls);
    let reopened = open_store(&state);
    assert_eq!(
        reopened.snapshot().window.tab.as_ref().unwrap().folder,
        child
    );
    reopened.shutdown(STORE_WAIT).unwrap();
}

#[test]
fn scale_cancels_unfinished_press_but_keeps_queued_keyboard_input_and_ime() {
    let (fixture, mut app, rx, base, _) = isolated("scale-queued");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    let release = app.details.pause_worker();
    app.details.find_departed(
        app.pane.as_ref().unwrap().listing().unwrap(),
        "child".into(),
    );
    host.event(&mut app, key(KeyName::Down, Mods::default()));
    host.event(
        &mut app,
        Event::Press {
            x: 530.,
            y: 130.,
            button: Button::Left,
            clicks: 1,
        },
    );
    assert!(app.details.captured());
    host.event(&mut app, preedit());
    host.event(&mut app, Event::Scale(1.5));
    assert!(!app.details.captured());
    assert!(app.details.queued_edits());
    host.event(&mut app, enter());
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while app.details.pending() || app.details.queued_edits() {
        assert!(Instant::now() < end);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    host.event(&mut app, enter());
    host.event(&mut app, Event::Preedit(None));
    assert_eq!(app.details.activation_row(), Some(1));
    no_launch(app, calls);
}

#[test]
fn scale_keeps_composition_in_charge_of_enter() {
    let (fixture, mut app, rx, base, _) = isolated("scale-preedit");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    host.event(&mut app, preedit());
    host.event(&mut app, Event::Scale(1.5));
    host.event(&mut app, enter());
    host.event(
        &mut app,
        Event::PressLost {
            button: Button::Left,
        },
    );
    host.event(&mut app, enter());
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn windows_ime_enabled_owns_enter_before_first_preedit() {
    let (fixture, mut app, rx, base, _) = isolated("ime-start");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    host.event(&mut app, Event::ImeEnabled);
    host.event(&mut app, enter());
    host.event(&mut app, Event::ImeDisabled);
    assert_eq!(app.details.activation_row(), Some(1));
    no_launch(app, calls);
}

#[test]
fn composition_enter_does_not_activate_old_cursor() {
    let (fixture, mut app, rx, base, _) = isolated("ime-commit");
    let calls = fake(&mut app);
    for name in ["alpha", "beta"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    host.event(&mut app, preedit());
    host.event(&mut app, enter());
    host.event(&mut app, Event::Text("b".into()));
    app.schedule_details(&mut host);
    assert_eq!(app.details.activation_row(), Some(2));
    host.event(&mut app, enter());
    host.failed_open(&mut app);
    assert_eq!(calls.try_recv().unwrap(), fixture.0.join("beta"));
    no_launch(app, calls);
}

#[test]
fn composition_cancel_blur_and_navigation_restore_plain_enter() {
    let (fixture, mut app, rx, base, _) = isolated("ime-reset");
    let calls = fake(&mut app);
    let file = fixture.0.join("alpha");
    fs::write(&file, []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    for cancel in [
        Event::Preedit(None),
        Event::ImeDisabled,
        Event::Focus(false),
        key(KeyName::Escape, Mods::default()),
    ] {
        host.event(&mut app, preedit());
        host.click(&mut app, 1, 1);
        host.click(&mut app, 1, 2);
        host.event(&mut app, enter());
        host.event(&mut app, cancel);
        host.event(&mut app, Event::Focus(true));
        assert!(app.files.poll().is_none());
        host.event(&mut app, enter());
        assert!(
            app.toast
                .as_deref()
                .is_none_or(|s| !s.contains("still opening"))
        );
        host.failed_open(&mut app);
        assert_eq!(calls.try_recv().unwrap(), file);
    }
    host.event(&mut app, preedit());
    app.navigate(&mut host, folder(base));
    finish(&mut app, &rx);
    host.click(&mut app, 1, 1);
    host.event(&mut app, enter());
    host.failed_open(&mut app);
    assert_eq!(calls.try_recv().unwrap(), file);
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn history_owns_enter_across_async_completion_and_consumes_dismissal() {
    for dismiss in [true, false] {
        let (_fixture, mut app, base) = hidden_pending_with(
            if dismiss {
                "files-dismiss"
            } else {
                "files-history"
            },
            |root| {
                fs::write(root.join("alpha"), []).unwrap();
            },
        );
        let calls = fake(&mut app);
        let mut host = Host::new(&mut app);
        host.event(&mut app, key(KeyName::Home, Mods::default()));
        app.open_history(&mut host);
        host.drain_until(&mut app, |a| !a.pane.as_ref().unwrap().view_pending());
        assert_eq!(app.details.activation_row(), Some(1));
        assert!(app.history_menu.is_some());
        if dismiss {
            host.click(&mut app, 1, 1);
            assert!(app.history_menu.is_none());
            host.click(&mut app, 1, 2);
        } else {
            host.event(&mut app, enter());
            assert_eq!(
                app.address.base().as_folder(),
                Some(&base.join_segment("child"))
            );
        }
        no_launch(app, calls);
    }
}

#[test]
fn address_submission_and_dismissal_never_open_files() {
    let (fixture, mut app, rx, base, _) = isolated("files-outside");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    host.submit(&mut app, fixture.0.join("alpha"));
    host.drain_until(&mut app, |a| {
        matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    assert_eq!(app.details.activation_row(), Some(1));
    for clicks in [1, 2] {
        if clicks == 2 {
            host.click(&mut app, 1, 1);
        }
        host.edit_address(&mut app);
        host.click(&mut app, 1, clicks);
        assert!(!app.address.active());
        host.click(&mut app, 1, 2);
    }
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn dispatcher_blocks_hidden_controls_and_stale_menu_requests() {
    use accesskit::{Action as A, ActionRequest, TreeId};
    let (_fixture, mut app, rx, base, _) = isolated("modal-dispatch");
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.layout_content((1280., 800.));
    app.address.render_test();
    let mut host = Host::new(&mut app);
    let action = |name: &str, action| {
        Event::Action(ActionRequest {
            target_node: a11y::id(name),
            action,
            target_tree: TreeId::ROOT,
            data: None,
        })
    };
    assert!(app.enabled(Control::Up));
    assert!(host.accessibility_accepts(a11y::id("Up")));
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
    // The previous frame still exposes Up; the live modal must win.
    host.event(&mut app, action("Up", A::Click));
    assert_eq!(app.address.base().as_folder(), Some(&base));
    host.tree = Host::frame(&app);
    assert!(host.accessibility_accepts(a11y::id("AddressEditMenu")));
    assert!(!host.accessibility_accepts(a11y::id("Sidebar.Pin.Home")));
    host.event(&mut app, action("Sidebar.Pin.Home", A::Focus));
    assert_eq!(app.region(), Region::Address);
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    app.address.render_test();
    host.tree = Host::frame(&app);
    assert!(!host.accessibility_accepts(a11y::id("AddressEditMenu")));
    assert!(app.route_event(&mut host, &action("AddressEditMenu", A::Click)));
    assert_eq!(app.region(), Region::Address);
    assert!(!app.address.modal_popup());
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn accessible_click_selects_without_opening() {
    let (fixture, mut app, rx, base, _) = isolated("files-access");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let focus = app.build_nodes(&mut tree, "Files", 1.);
    let target_node = tree
        .end(focus)
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("alpha"))
        .unwrap()
        .0;
    host.edit_address(&mut app);
    host.event(
        &mut app,
        Event::Action(accesskit::ActionRequest {
            target_node,
            action: accesskit::Action::Click,
            target_tree: accesskit::TreeId::ROOT,
            data: None,
        }),
    );
    assert!(!app.address.active());
    assert_eq!(app.details.activation_row(), Some(1));
    no_launch(app, calls);
}

const STORE_WAIT: Duration = Duration::from_secs(5);

fn open_store(dir: &Fixture) -> Store {
    Store::open(dir.0.join("settings.ini"), |_| false, STORE_WAIT).unwrap()
}

#[test]
fn startup_files_fail_as_folders_without_dispatch_or_replacing_the_saved_visit() {
    for explicit in [false, true] {
        let (fixture, mut app, _rx, base, _) = isolated(if explicit {
            "session-cli-file"
        } else {
            "session-restored-file"
        });
        let calls = fake(&mut app);
        let mut host = Host::new(&mut app);
        let saved = Tab {
            folder: base.join_segment("child"),
            view: View::Details,
            sort: mdfile_core::listing::Sort::DEFAULT,
        };
        let mut store = open_store(&fixture);
        store.set_committed(Some(saved.clone())).unwrap();
        store.shutdown(STORE_WAIT).unwrap();
        let target = if explicit {
            let file = fixture.0.join("explicit.txt");
            app.opts = crate::parse_options([file.clone().into_os_string()], None, Instant::now())
                .unwrap();
            file
        } else {
            let former = fixture.0.join("child");
            fs::remove_dir(&former).unwrap();
            former
        };
        fs::write(&target, b"not a directory").unwrap();
        *app.session.test_store() = Some(open_store(&fixture));
        let pane = app.pane.take().unwrap();
        app.start_visit(&mut host, pane);
        assert_eq!(
            app.address.base().as_folder().unwrap().to_path_buf(),
            target
        );
        host.drain_until(&mut app, |a| !a.pane.as_ref().unwrap().phase().is_loading());
        assert!(matches!(
            app.pane.as_ref().unwrap().phase(),
            PanePhase::Failed(_)
        ));
        app.session
            .test_store()
            .take()
            .unwrap()
            .shutdown(STORE_WAIT)
            .unwrap();
        no_launch(app, calls);
        let reopened = open_store(&fixture);
        assert_eq!(reopened.snapshot().window.tab.as_ref(), Some(&saved));
        reopened.shutdown(STORE_WAIT).unwrap();
    }
}

fn streamed_selection(back: bool) {
    let (fixture, mut app, rx, base, _) =
        isolated(if back { "stream-back" } else { "stream-target" });
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    // Keep settings and lock files outside both watched listings.
    let dir = fixture.0.with_extension("state");
    fs::create_dir(&dir).unwrap();
    let state = Fixture(dir);
    *app.session.test_store() = Some(open_store(&state));
    for name in ["alpha", "beta", "gamma", "delta"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    let target = Destination {
        folder: base.clone(),
        select: Some(FileTarget {
            name: "alpha".into(),
            hidden: false,
        }),
    };
    if back {
        app.begin_navigation(target.clone(), None, Instant::now());
        finish(&mut app, &rx);
        assert_eq!(app.details.activation_row(), Some(1));
        app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
        finish(&mut app, &rx);
    }
    app.pane.as_mut().unwrap().set_batch_options(
        mdshared_app::dirlist::BatchOptions::new()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    if back {
        host.event(
            &mut app,
            key(
                KeyName::Left,
                Mods {
                    alt: true,
                    ..Default::default()
                },
            ),
        );
    } else {
        host.submit(&mut app, fixture.0.join("alpha"));
    }
    host.drain_until(&mut app, |a| {
        a.pane.as_ref().unwrap().row_count() >= 3 && a.pane.as_ref().unwrap().is_provisional()
    });
    let pane = app.pane.as_ref().unwrap();
    let row = (0..3)
        .find(|&i| {
            let e = pane.row(i).unwrap();
            e.kind == mdshared_app::dirlist::Kind::File && e.name != "alpha"
        })
        .unwrap();
    let selected = pane.path_at(row).unwrap();
    host.click(&mut app, row, 1);
    assert_eq!(app.details.activation_row(), Some(row));
    host.drain_until(&mut app, |a| {
        matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    // Superseding automatic selection must not bypass the session commit.
    app.session
        .test_store()
        .take()
        .unwrap()
        .shutdown(STORE_WAIT)
        .unwrap();
    let reopened = open_store(&state);
    assert_eq!(
        reopened.snapshot().window.tab.as_ref().unwrap().folder,
        base
    );
    reopened.shutdown(STORE_WAIT).unwrap();
    host.event(&mut app, enter());
    host.failed_open(&mut app);
    assert_eq!(calls.try_recv().unwrap(), selected);
    no_launch(app, calls);
}

#[test]
fn streamed_input_supersedes_back_bookmark() {
    streamed_selection(true);
}

#[test]
fn streamed_input_supersedes_address_target() {
    streamed_selection(false);
}
