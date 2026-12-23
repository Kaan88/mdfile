use super::*;
mod clipboard;
mod ownership;
mod page_barrier;
mod palette;
mod reconcile;
mod split;
#[cfg(feature = "a11y")]
mod tabs_a11y;
mod tabs_live;
mod thumbs;
mod title;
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
    ime_cancels: usize,
    redraws: usize,
    listing_timers: usize,
    closing: bool,
    forgotten: usize,
    cursor: Cursor,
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
    fn gfx(&mut self) -> Option<&mut Gfx> {
        Some(&mut self.gfx)
    }
    fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static {
        let tx = self.tx.clone();
        move |msg| {
            let _ = tx.send(msg);
        }
    }
    fn address_input(&mut self, address: &mut AddressBar, event: &Event) -> (bool, Option<Action>) {
        let (taken, _, action) = address.route(&mut self.gfx, 1., self.mods, event, Instant::now());
        // As the real one does on every move.
        if let Event::PointerMove { x, y } = event {
            self.cursor = address.cursor_at(*x, *y);
        }
        (taken, action)
    }
    fn schedule_address(&mut self, _: &AddressBar) {}
    fn request_redraw(&mut self, _: Rect) {
        self.redraws += 1;
    }
    fn request_redraw_all(&mut self) {
        self.redraws += 1;
    }
    fn cancel_ime_composition(&mut self) {
        self.ime_cancels += 1;
    }
    fn clear_ime_focus(&mut self) {
        self.ime_clears += 1;
    }
    fn forget_click(&mut self) {
        self.forgotten += 1;
    }
    fn set_cursor(&mut self, cursor: Cursor) {
        self.cursor = cursor;
    }
    fn set_dark(&mut self, _: bool) {}
    fn timer_at(&mut self, name: &str, _: Instant) {
        self.closing |= name == "close";
        if name == "listing" {
            self.listing_timers += 1;
        }
    }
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
            ime_cancels: 0,
            redraws: 0,
            listing_timers: 0,
            closing: false,
            forgotten: 0,
            cursor: Cursor::Default,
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

    fn paint_rows(&mut self, app: &mut MdfileApp) {
        let mut image = mdshared_text::Bitmap::new(self.size.0 as _, self.size.1 as _);
        let mut p = Painter::new(&mut image, &mut self.gfx, 1.);
        app.draw_content(&mut p, self.size, true, Instant::now());
        assert!(!app.page_blocks_details());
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
fn grid_preview_routes_real_cells_and_switches_back() {
    let (fixture, mut app, rx, base, _) = isolated("grid-preview");
    fs::write(fixture.0.join("alpha"), []).unwrap();
    let calls = fake(&mut app);
    app.details.set_view(View::Grid);
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    let button = Button::Left;
    for clicks in [1, 2] {
        host.event(
            &mut app,
            Event::Press {
                x: 400.,
                y: 155.,
                button,
                clicks,
            },
        );
        host.event(
            &mut app,
            Event::Release {
                x: 400.,
                y: 155.,
                button,
            },
        );
        assert_eq!(app.details.activation_row(), Some(1));
    }
    assert_eq!(
        calls.recv_timeout(STORE_WAIT).unwrap(),
        fixture.0.join("alpha")
    );
    host.failed_open(&mut app);
    host.event(&mut app, key(KeyName::End, Mods::default()));
    host.event(
        &mut app,
        Event::Press {
            x: 300.,
            y: 155.,
            button,
            clicks: 1,
        },
    );
    host.event(
        &mut app,
        Event::Release {
            x: 300.,
            y: 155.,
            button,
        },
    );
    host.paint_rows(&mut app);
    host.event(&mut app, enter());
    assert!(app.details_disarmed);
    host.event(&mut app, key(KeyName::Left, Mods::default()));
    assert_eq!(app.details.activation_row(), Some(0));
    host.paint_rows(&mut app);
    host.event(
        &mut app,
        key(
            KeyName::Char('1'),
            Mods {
                ctrl: true,
                shift: true,
                ..Mods::default()
            },
        ),
    );
    host.paint_rows(&mut app);
    host.click(&mut app, 1, 1);
    assert_eq!(app.details.activation_row(), Some(1));
    host.event(&mut app, key(KeyName::F(2), Mods::default()));
    host.paint_rows(&mut app);
    host.event(&mut app, key(KeyName::Left, Mods::default()));
    assert_eq!(app.details.activation_row(), Some(0));
    no_launch(app, calls);
}

#[test]
fn joined_pages_virtual_preflight_observes_close_travel_and_timeout() {
    use mdfile_win::shell_address::Alias;
    for mode in ["close", "travel", "timeout", "complete"] {
        let (_fixture, mut app, _rx, base, _) = isolated(&format!("alias-{mode}"));
        let calls = fake(&mut app);
        let mut host = Host::new(&mut app);
        let (sent, observed) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        app.address.virtual_preflight = Some((sent, paused));
        host.edit_address(&mut app);
        let alias = Alias::RecycleBinFolder;
        host.event(&mut app, Event::Text(alias.address()));
        host.event(&mut app, enter());
        assert_eq!(observed.recv_timeout(STORE_WAIT).unwrap(), alias);
        match mode {
            "close" => app.cancel_launches(),
            "travel" => app.begin_navigation(folder(base), None, Instant::now()),
            "timeout" => {
                assert!(
                    app.address
                        .poll(Instant::now() + Duration::from_secs(60))
                        .is_none()
                );
            }
            _ => {}
        }
        resume.send(()).unwrap();
        if mode == "complete" {
            assert_eq!(observed.recv_timeout(STORE_WAIT).unwrap(), alias);
        }
        assert_eq!(
            observed.recv_timeout(STORE_WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "{mode}"
        );
        no_launch(app, calls);
    }
}

#[cfg(windows)]
#[test]
fn joined_pages_paused_explorer_checks_published_drive_before_host_wake() {
    use mdfile_core::location::PathRoot;
    use std::sync::atomic::AtomicBool;
    for (replaced, closing) in [(false, false), (true, false), (false, true)] {
        let (_fixture, mut app, rx, base, _) =
            isolated(&format!("paused-recovery-{replaced}-{closing}"));
        let PathRoot::Drive(letter) = *base.root() else {
            panic!()
        };
        let token = Arc::new(AtomicBool::new(false));
        app.places.fixture_retirement = Some((letter, token.clone()));
        let calls = fake(&mut app);
        app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
        finish(&mut app, &rx);
        let mut host = Host::new(&mut app);
        let mut image = mdshared_text::Bitmap::new(1280, 800);
        let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
        app.draw_content(&mut p, (1280., 800.), true, Instant::now());
        let (ready, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        app.pages.pause_recovery = Some((ready, paused));
        host.event(&mut app, traversal(KeyName::Tab, false));
        host.event(&mut app, enter());
        started.recv_timeout(STORE_WAIT).unwrap();
        // DriveFeed publication precedes Msg::Places. No cancellation or
        // other host action can explain rejection during this interval.
        token.store(replaced, Ordering::Release);
        if closing {
            app.cancel_launches();
            resume.send(()).unwrap();
            // Cancellation detaches the result receiver, so observe the
            // worker's final handoff directly while the app is still alive.
            assert_eq!(
                started.recv_timeout(STORE_WAIT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            assert!(!token.load(Ordering::Acquire));
            no_launch(app, calls);
            continue;
        }
        resume.send(()).unwrap();
        let message = host.rx.recv_timeout(STORE_WAIT).unwrap();
        assert!(matches!(message, Msg::Recovery(_)));
        app.route_message(&mut host, message);
        let toast = app.toast.as_deref().unwrap();
        assert_eq!(toast.contains("Drive changed"), replaced, "{toast}");
        assert_eq!(toast.contains("fake: Explorer"), !replaced, "{toast}");
        no_launch(app, calls);
    }
}

#[test]
fn joined_pages_close_retires_file_preflight_before_persistence() {
    let (fixture, mut app, rx, base, _) = isolated("closing-open");
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    let (ready, started) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = std::sync::Mutex::new(paused);
    let (sent, calls) = mpsc::channel();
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
    host.click(&mut app, 1, 1);
    host.event(&mut app, enter());
    started.recv_timeout(STORE_WAIT).unwrap();
    app.cancel_launches();
    resume.send(()).unwrap();
    assert!(matches!(
        host.rx.recv_timeout(STORE_WAIT).unwrap(),
        Msg::FileOpen(_)
    ));
    assert_eq!(
        app.files.poll().unwrap().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    no_launch(app, calls);
}

#[test]
fn startup_rows_require_body_paint_before_pointer_or_keyboard_input() {
    for ready in [false, true] {
        let (fixture, mut app, rx, _, _) = isolated(if ready {
            "startup-ready-input"
        } else {
            "startup-stream-input"
        });
        let calls = fake(&mut app);
        for name in ["alpha", "beta", "gamma", "delta"] {
            fs::write(fixture.0.join(name), []).unwrap();
        }
        app.opts.start_folder = Some(fixture.0.clone());
        let mut host = Host::new(&mut app);
        let mut pane = app.pane.take().unwrap();
        pane.set_batch_options(
            pane.batch_options()
                .with_max_entries(1)
                .with_max_pending_batches(1),
        );
        app.pane = Some(pane);
        app.start_visit(&mut host);
        let mut image = mdshared_text::Bitmap::new(1280, 800);
        if ready {
            // An input-driven redraw may have painted the quiet header alone.
            let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
            app.draw_content(&mut p, host.size, true, Instant::now());
        }
        rx.recv_timeout(STORE_WAIT).unwrap();
        app.route_message(&mut host, Msg::Listing);
        assert!(app.pane.as_ref().unwrap().is_provisional());
        let blocked = |app: &mut MdfileApp, host: &mut Host| {
            let revision = app.details.input_revision();
            for button in [Button::Right, Button::Left] {
                host.event(
                    app,
                    Event::Press {
                        x: 530.,
                        y: 130.,
                        button,
                        clicks: 1,
                    },
                );
                assert!(!app.details.captured());
                host.event(
                    app,
                    Event::Release {
                        x: 530.,
                        y: 130.,
                        button,
                    },
                );
                assert!(app.details.selection().is_empty(), "{button:?}");
            }
            host.event(app, key(KeyName::Home, Mods::default()));
            host.event(app, enter());
            host.event(app, preedit());
            let first = app.pane.as_ref().unwrap().row(0).unwrap();
            host.event(app, Event::Text(first.name.to_string_lossy().into_owned()));
            assert_eq!(app.details.input_revision(), revision);
            assert!(app.details.selection().is_empty());
        };
        blocked(&mut app, &mut host);
        if ready {
            host.drain_until(&mut app, |a| {
                matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
            });
        } else {
            app.initial_paint_due(&mut host);
            assert!(app.pane.as_ref().unwrap().is_provisional());
        }
        blocked(&mut app, &mut host);
        if !ready {
            let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
            p.clip(app.skin.title_rect(1280.));
            app.draw_content(&mut p, host.size, true, Instant::now());
            blocked(&mut app, &mut host);
        }
        #[cfg(feature = "a11y")]
        assert!(!Host::frame(&app).accepts(a11y::id("Details.Items")));
        host.event(&mut app, traversal(KeyName::Tab, false));
        assert_eq!(app.region(), Region::Header);
        host.event(&mut app, traversal(KeyName::Tab, true));
        assert_eq!(app.region(), Region::Rows);
        host.event(&mut app, preedit());
        host.paint_rows(&mut app);
        #[cfg(feature = "a11y")]
        assert!(Host::frame(&app).accepts(a11y::id("Details.Items")));
        host.click(&mut app, 0, 1);
        assert_eq!(app.details.selection().single(), Some(0));
        assert_eq!(app.details.activation_row(), None);
        host.event(&mut app, Event::ImeDisabled);
        assert_eq!(app.details.activation_row(), Some(0));
        no_launch(app, calls);
    }
}

#[test]
fn provisional_marquee_requires_painted_rows_for_preview_and_release() {
    let (fixture, mut app, rx, base, _) = isolated("marquee-stream-input");
    let calls = fake(&mut app);
    for name in ["alpha", "beta", "gamma"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    let mut host = Host::new(&mut app);
    // One full row plus a fraction of the next, so a second batch makes
    // autoscroll possible while the old frame still has just one row.
    host.size.1 = 180.;
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    app.begin_navigation(folder(base), None, Instant::now());
    for count in 1..=2 {
        rx.recv_timeout(STORE_WAIT).unwrap();
        app.route_message(&mut host, Msg::Listing);
        assert_eq!(app.pane.as_ref().unwrap().row_count(), count);
        if count == 1 {
            host.paint_rows(&mut app);
        }
    }
    let press = Event::Press {
        x: 530.,
        y: 130.,
        button: Button::Left,
        clicks: 1,
    };
    let motion = Event::PointerMove { x: 650., y: 158. };
    let release = Event::Release {
        x: 650.,
        y: 158.,
        button: Button::Left,
    };
    for ctrl in [false, true] {
        for shift in [false, true] {
            host.click(&mut app, 0, 1);
            host.mods = Mods {
                ctrl,
                shift,
                ..Mods::default()
            };
            app.route_event(&mut host, &press);
            assert!(app.details.captured());
            app.route_event(&mut host, &motion);
            assert_eq!(app.details.selection().single(), Some(0));
            let now = Instant::now();
            assert!(app.advance_details(now));
            assert_eq!(app.details.selection().single(), Some(0));
            app.advance_details(now + Duration::from_millis(30));
            assert!(app.details.scroll_offset() > 0.);
            assert_eq!(app.details.selection().single(), Some(0));
            app.route_event(&mut host, &release);
            assert_eq!(app.details.selection().single(), Some(0));
            assert!(!app.details.captured());
            host.event(&mut app, key(KeyName::Home, Mods::default()));
        }
    }
    // A coalesced move can leave release as the first threshold crossing.
    app.route_event(&mut host, &press);
    app.route_event(&mut host, &release);
    assert_eq!(app.details.selection().single(), Some(0));
    host.event(&mut app, press);
    host.event(&mut app, motion);
    let mut image = mdshared_text::Bitmap::new(1280, 180);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    p.clip(Rect::new(0., 0., 1280., 144.));
    app.draw_content(&mut p, host.size, true, Instant::now());
    assert_eq!(app.details.selection().single(), Some(0));
    host.paint_rows(&mut app);
    assert_eq!(app.details.selection().len(), 2);
    host.event(&mut app, release);
    assert_eq!(app.details.selection().len(), 2);
    no_launch(app, calls);
}

#[test]
fn additive_marquee_keeps_end_selection_beyond_the_stream_paint() {
    let (fixture, mut app, rx, base, _) = isolated("marquee-stream-add");
    let calls = fake(&mut app);
    for name in ["alpha", "beta", "gamma"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    let mut host = Host::new(&mut app);
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    app.begin_navigation(folder(base), None, Instant::now());
    for count in 1..=3 {
        rx.recv_timeout(STORE_WAIT).unwrap();
        app.route_message(&mut host, Msg::Listing);
        assert_eq!(app.pane.as_ref().unwrap().row_count(), count);
        if count == 1 {
            host.paint_rows(&mut app);
            continue;
        }
        // First add the painted row to End's selection. Then leave an
        // unpainted gap: even Ctrl+Shift must not fill it.
        host.event(&mut app, key(KeyName::End, Mods::default()));
        assert_eq!(app.details.selection().single(), Some(count - 1));
        host.mods = Mods {
            ctrl: true,
            shift: count == 3,
            ..Mods::default()
        };
        for event in [
            Event::Press {
                x: 530.,
                y: 130.,
                button: Button::Left,
                clicks: 1,
            },
            Event::PointerMove { x: 650., y: 135. },
            Event::Release {
                x: 650.,
                y: 190.,
                button: Button::Left,
            },
        ] {
            app.route_event(&mut host, &event);
            if !matches!(event, Event::Press { .. }) {
                let selected = app.details.selection();
                assert_eq!(selected.iter().collect::<Vec<_>>(), [0, count - 1]);
                assert_eq!(selected.cursor(), Some(0));
            }
        }
    }
    no_launch(app, calls);
}

#[test]
fn appended_stream_rows_wait_for_body_paint_without_blocking_the_prefix() {
    let (fixture, mut app, rx, base, _) = isolated("appended-stream-input");
    let calls = fake(&mut app);
    for name in ["alpha", "beta", "gamma"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    let mut host = Host::new(&mut app);
    let pane = app.pane.as_mut().unwrap();
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    app.begin_navigation(folder(base), None, Instant::now());
    let next = |host: &mut Host, app: &mut MdfileApp, count| {
        rx.recv_timeout(STORE_WAIT).unwrap();
        app.route_message(host, Msg::Listing);
        let pane = app.pane.as_ref().unwrap();
        assert!(pane.is_provisional());
        assert_eq!(pane.row_count(), count);
    };
    next(&mut host, &mut app, 1);
    host.paint_rows(&mut app);
    next(&mut host, &mut app, 2);
    let context = |host: &mut Host, app: &mut MdfileApp, row: usize| {
        host.event(
            app,
            Event::Press {
                x: 530.,
                y: 130. + 28. * row as f32,
                button: Button::Right,
                clicks: 1,
            },
        );
    };
    #[cfg(feature = "a11y")]
    let options = |app: &MdfileApp| {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "Files", 1.);
        tree.end(focus)
            .nodes
            .iter()
            .find(|(id, _)| *id == a11y::id("Details.Items"))
            .unwrap()
            .1
            .children()
            .to_vec()
    };
    #[cfg(feature = "a11y")]
    let select = |host: &mut Host, app: &mut MdfileApp, index: usize| {
        host.tree = Host::frame(app);
        host.event(
            app,
            Event::Action(accesskit::ActionRequest {
                target_node: options(app)[index],
                action: accesskit::Action::Click,
                target_tree: accesskit::TreeId::ROOT,
                data: None,
            }),
        );
    };
    for partial in [false, true] {
        if partial {
            // Draw traverses both rows, but only the first lies in the clip.
            let mut image = mdshared_text::Bitmap::new(1280, 800);
            let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
            p.clip(Rect::new(0., 0., 1280., 144.));
            app.draw_content(&mut p, host.size, true, Instant::now());
        }
        host.click(&mut app, 0, 1);
        assert_eq!(app.details.activation_row(), Some(0));
        let revision = app.details.input_revision();
        context(&mut host, &mut app, 1);
        assert_eq!(app.details.activation_row(), Some(0));
        host.click(&mut app, 1, 1);
        assert_eq!(app.details.input_revision(), revision);
        assert_eq!(app.details.activation_row(), Some(0));
        #[cfg(feature = "a11y")]
        assert_eq!(options(&app).len(), 1);
    }
    // Keyboard navigation still uses the streamed model, not pointer hits.
    host.event(&mut app, key(KeyName::End, Mods::default()));
    assert_eq!(app.details.activation_row(), Some(1));
    #[cfg(feature = "a11y")]
    select(&mut host, &mut app, 0);
    #[cfg(not(feature = "a11y"))]
    host.event(&mut app, key(KeyName::Home, Mods::default()));
    assert_eq!(app.details.activation_row(), Some(0));
    host.click(&mut app, 1, 1);
    assert_eq!(app.details.activation_row(), Some(0));
    host.paint_rows(&mut app);
    #[cfg(feature = "a11y")]
    assert_eq!(options(&app).len(), 2);
    // The rejected click must not count as half of a folder activation.
    let generation = app.pane.as_ref().unwrap().generation();
    host.click(&mut app, 1, 2);
    assert_eq!(app.pane.as_ref().unwrap().generation(), generation);
    assert_eq!(app.details.activation_row(), Some(1));
    context(&mut host, &mut app, 0);
    assert_eq!(app.details.activation_row(), Some(0));
    context(&mut host, &mut app, 1);
    assert_eq!(app.details.activation_row(), Some(1));
    #[cfg(feature = "a11y")]
    {
        select(&mut host, &mut app, 0);
        select(&mut host, &mut app, 1);
        assert_eq!(app.details.activation_row(), Some(1));
    }
    no_launch(app, calls);
}

#[test]
fn joined_pages_fast_commit_blocks_prior_frame_enter_and_clicks() {
    let (fixture, mut app, rx, base, _) = isolated("rapid-visit");
    fs::write(fixture.0.join("alpha"), []).unwrap();
    fs::write(fixture.0.join("child").join("beta"), []).unwrap();
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut p, (1280., 800.), true, Instant::now());
    app.begin_navigation(
        Destination {
            folder: base.join_segment("child"),
            select: Some(FileTarget {
                name: "beta".into(),
                hidden: false,
            }),
        },
        None,
        Instant::now(),
    );
    host.drain_until(&mut app, |a| {
        matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    assert_eq!(app.details.activation_row(), Some(0));
    host.event(&mut app, enter());
    host.click(&mut app, 0, 1);
    host.click(&mut app, 0, 2);
    // Wait for every sender, including a worker still on its way to dispatch.
    let after_paint = fake(&mut app);
    assert_eq!(
        calls.recv_timeout(STORE_WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut p, (1280., 800.), true, Instant::now());
    host.click(&mut app, 0, 2);
    host.event(&mut app, enter());
    host.failed_open(&mut app);
    assert_eq!(
        after_paint.try_recv().unwrap(),
        fixture.0.join("child").join("beta")
    );
    no_launch(app, after_paint);
}

#[cfg(windows)]
#[test]
fn joined_pages_mapped_submit_obeys_server_admission_before_reader_start() {
    use mdfile_core::{
        location::PathRoot,
        net::OpKind,
        sidebar::{DriveUpdate, Kind, Volume},
    };
    let (_fixture, mut app, _rx, base, _) = isolated("pages-mapped-admission");
    let PathRoot::Drive(c) = *base.root() else {
        panic!()
    };
    let calls = fake(&mut app);
    let net = app.state.process.caches.net.clone();
    app.pane = Some(real_pane_listing(&net, || {}));
    let mut host = Host::new(&mut app);
    // Feed a synthetic mapping for the fixture's local letter. Even if
    // admission regresses the only submitted path is a temporary directory.
    let mut update = DriveUpdate::disconnected(if c == 'Z' { 'Y' } else { 'Z' }).unwrap();
    let mut volume = Volume::fast(format!("{c}:\\").into(), Kind::Network);
    volume.identity_confirmed = true;
    volume.remote_target = Some(r"\\fixture\media".into());
    update.rows.push(volume);
    app.places.fixture_update = Some(update);
    app.route_message(&mut host, Msg::Places);
    let unc = FolderPath::new(PathRoot::unc("fixture", "media"), vec![]).into();
    let held: Vec<_> = (0..net.config().max_ops_per_server)
        .map(|_| {
            net.acquire(&unc, OpKind::FolderRead, Instant::now())
                .unwrap()
        })
        .collect();
    host.edit_address(&mut app);
    host.event(&mut app, Event::Text(format!("{}\\", base.edit_text())));
    host.event(&mut app, enter());
    assert!(!app.address.active());
    let pane = app.pane.as_ref().unwrap();
    assert_eq!(pane.target_location().unwrap().as_folder(), Some(&base));
    assert!(
        matches!(pane.phase(),PanePhase::Failed(e) if e.kind==mdfile_core::listing::ListingErrorKind::Busy)
    );
    assert!(pane.active_read_id().is_none());
    // Positive control for the retired-drive focus test. A live mapping
    // retries on activation; the held permits keep the reader from starting.
    let generation = pane.generation();
    host.event(&mut app, Event::Focus(false));
    host.event(&mut app, Event::Focus(true));
    let pane = app.pane.as_ref().unwrap();
    assert_ne!(pane.generation(), generation);
    assert!(pane.active_read_id().is_none());
    drop(held);
    net.reachability()
        .record_timeout_location(&unc, Instant::now());
    host.event(&mut app, key(KeyName::F(5), Mods::default()));
    // F5 preserves the original error under quarantine. A new explicit
    // visit instead reports that the read was skipped.
    assert!(app.pane.as_ref().unwrap().active_read_id().is_none());
    host.edit_address(&mut app);
    host.event(&mut app, Event::Text(format!("{}\\", base.edit_text())));
    host.event(&mut app, enter());
    assert!(matches!(app.pane.as_ref().unwrap().phase(),PanePhase::Failed(e) if e.cached_failure));
    no_launch(app, calls);
}

#[cfg(all(windows, feature = "a11y"))]
#[test]
fn joined_pages_live_layout_popup_and_retired_recovery() {
    use accesskit::{Action as A, ActionRequest, TreeId};
    use mdfile_core::{location::PathRoot, sidebar::DriveUpdate};
    let (_fixture, mut app, rx, base, _) = isolated("pages-dispatch");
    let PathRoot::Drive(letter) = *base.root() else {
        panic!()
    };
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    let draw = |host: &mut Host, app: &mut MdfileApp, width: f32| {
        let mut image = mdshared_text::Bitmap::new(width as _, 800);
        let mut painter = Painter::new(&mut image, &mut host.gfx, 1.);
        app.draw_content(&mut painter, (width, 800.), true, Instant::now());
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "Files", 1.);
        let snapshot = tree.end(focus);
        let (id, node) = snapshot
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Open in Explorer"))
            .unwrap();
        assert!(!tree.accepts(a11y::id("Details.Items")));
        host.tree = tree;
        (*id, node.bounds().unwrap(), focus)
    };
    for (width, left) in [(699., 0.), (700., 240.), (1280., 240.)] {
        let (_, rect, _) = draw(&mut host, &mut app, width);
        assert_eq!(app.details.pane_rect((width, 800.)).x, left);
        assert!(((rect.x0 + rect.x1) - (width + left) as f64).abs() < 1.);
    }
    let (id, rect, _) = draw(&mut host, &mut app, 1280.);
    let invoke = || {
        Event::Action(ActionRequest {
            target_node: id,
            action: A::Click,
            target_tree: TreeId::ROOT,
            data: None,
        })
    };
    let x = rect.x0 as f32 + 5.;
    let y = rect.y0 as f32 + 5.;
    let press = || Event::Press {
        x,
        y,
        button: Button::Left,
        clicks: 1,
    };
    let release = || Event::Release {
        x,
        y,
        button: Button::Left,
    };
    host.event(&mut app, press());
    assert!(app.pages.captured());
    assert!(!app.enabled(Control::Forward));
    for (target_node, action) in [
        (a11y::id("stale"), A::Click),
        (a11y::id(Control::Forward.label()), A::Click),
        (a11y::id(Control::Refresh.label()), A::Expand),
        (id, A::ScrollIntoView),
    ] {
        host.event(
            &mut app,
            Event::Action(ActionRequest {
                target_node,
                action,
                target_tree: TreeId::ROOT,
                data: None,
            }),
        );
        assert!(app.pages.captured());
    }
    let Event::Action(mut focus_request) = invoke() else {
        unreachable!()
    };
    focus_request.action = A::Focus;
    host.event(&mut app, Event::Action(focus_request));
    assert!(!app.pages.captured());
    host.event(&mut app, release());
    assert!(!app.pages.recovery_pending());
    assert_eq!(draw(&mut host, &mut app, 1280.).2, id);
    host.event(&mut app, press());
    assert!(app.pages.captured());
    host.event(
        &mut app,
        Event::Action(ActionRequest {
            target_node: a11y::id(Control::Refresh.label()),
            action: A::Click,
            target_tree: TreeId::ROOT,
            data: None,
        }),
    );
    assert!(!app.pages.captured());
    host.event(&mut app, release());
    assert!(!app.pages.recovery_pending());
    host.event(&mut app, press());
    assert!(app.pages.captured());
    let toggle = || {
        key(
            KeyName::Char('b'),
            Mods {
                ctrl: true,
                ..Default::default()
            },
        )
    };
    host.event(&mut app, toggle());
    host.event(&mut app, release());
    assert!(!app.pages.recovery_pending());
    let (_, rect, _) = draw(&mut host, &mut app, 1280.);
    assert!((rect.x0 + rect.x1 - 1280.).abs() < 1.);
    host.event(&mut app, toggle());
    draw(&mut host, &mut app, 1280.);
    host.event(&mut app, traversal(KeyName::Tab, false));
    assert_eq!(draw(&mut host, &mut app, 1280.).2, id);
    host.event(&mut app, traversal(KeyName::Tab, false));
    assert_eq!(app.region(), Region::Address);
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
    host.event(&mut app, invoke());
    assert!(!app.pages.recovery_pending());
    host.tree = Host::frame(&app);
    assert!(!host.accessibility_accepts(id));
    app.address.blur();
    draw(&mut host, &mut app, 1280.);
    app.open_history(&mut host);
    host.event(&mut app, invoke());
    assert!(!app.pages.recovery_pending());
    assert!(!Host::frame(&app).accepts(id));
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    draw(&mut host, &mut app, 1280.);
    host.event(&mut app, press());
    assert!(app.pages.captured());
    host.event(&mut app, invoke());
    assert!(!app.pages.captured());
    host.event(&mut app, release());
    assert!(app.pages.recovery_pending());
    let result = host.rx.recv_timeout(STORE_WAIT).unwrap();
    assert!(matches!(result, Msg::Recovery(_)));
    app.places.fixture_update = DriveUpdate::disconnected(letter);
    app.route_message(&mut host, result);
    assert!(!app.pages.recovery_pending());
    assert!(app.toast.is_none());
    host.event(&mut app, invoke());
    assert!(!app.pages.recovery_pending());
    assert!(!Host::frame(&app).accepts(id));
    no_launch(app, calls);
}

#[test]
fn joined_pages_cancel_and_return_do_not_arm_a_file_before_repaint() {
    let (fixture, mut app, rx, base, _) = isolated("pages-file");
    fs::write(fixture.0.join("alpha"), []).unwrap();
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.click(&mut app, 1, 1);
    let intent = input(&mut app, enter()).unwrap();
    let now = Instant::now();
    app.begin_navigation(folder(base.join_segment("child")), None, now);
    let at = now + Duration::from_secs(2);
    app.pane.as_mut().unwrap().tick(at);
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut p, (1280., 800.), true, at);
    host.event(&mut app, enter());
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Ready { .. }
    ));
    assert_eq!(app.details.activation_row(), Some(1));
    app.activate_file(intent, true, host.sender()).unwrap();
    host.event(&mut app, enter());
    host.click(&mut app, 1, 1);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut p, (1280., 800.), true, at);
    host.click(&mut app, 1, 2);
    no_launch(app, calls);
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
    host.paint_rows(&mut app);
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
    host.paint_rows(&mut app);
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
        app.start_visit(&mut host);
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

#[cfg(all(windows, feature = "measure-m1"))]
#[test]
fn measurement_capture_tracks_painted_pages_and_row_barrier() {
    use mdfile_core::location::PathRoot;
    use mdshared_app::{dirlist::BatchOptions, dirwatch::Signal};
    use mdshared_text::Bitmap;

    let (fixture, mut app, _rx, base, drives) = isolated("capture-pages");
    let PathRoot::Drive(letter) = *base.root() else {
        panic!("local fixture required");
    };
    for name in ["c", "b", "a"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    let mut host = Host::new(&mut app);
    app.pane.as_mut().unwrap().set_batch_options(
        BatchOptions::new()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    app.begin_navigation(folder(base), None, Instant::now());
    let damage = Rect::new(0., 0., 1280., 800.);
    let mut image = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut draw = |app: &mut MdfileApp| {
        let mut p = Painter::new(&mut image, &mut gfx, 1.);
        app.sidebar.begin_measurement(damage);
        app.draw_content(&mut p, (1280., 800.), false, Instant::now());
        assert_eq!(app.sidebar.painted_pins(), 7);
        app.measurement_paint(damage)
    };
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Loading { .. }
    ));
    assert!(draw(&mut app).is_none());
    host.drain_until(&mut app, |a| a.pane.as_ref().unwrap().is_provisional());
    let streamed = draw(&mut app).unwrap();
    assert!(!streamed.complete);
    assert!((1..4).contains(&streamed.rows));

    host.drain_until(&mut app, |a| {
        matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    let ready = draw(&mut app).unwrap();
    assert!(ready.complete);
    assert_eq!((ready.rows, ready.files), (4, 3));

    // Geometry invalidation alone must block the still-valid row hits.
    app.pages.geometry_changed();
    assert!(
        app.details
            .measurement(app.pane.as_ref().unwrap(), damage)
            .is_some()
    );
    assert!(app.measurement_paint(damage).is_none());
    assert!(draw(&mut app).unwrap().complete);

    // Reclassify only in memory, after the local read. Never attempt recovery.
    drives.set_remote_unknown(letter);
    let pane = app.pane.as_mut().unwrap();
    let update = pane.handle_watch_report(pane.generation(), vec![Signal::Lost], Instant::now());
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    app.pages.observe(pane);
    app.details.update(pane, update);
    let obscured = draw(&mut app);
    // The banner leaves real rows underneath. Only the page guard rejects them.
    assert_eq!(
        app.details
            .measurement(app.pane.as_ref().unwrap(), damage)
            .unwrap()
            .rows,
        4
    );
    assert!(obscured.is_none());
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
    host.paint_rows(&mut app);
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
    host.paint_rows(&mut app);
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
