use super::*;
use mdshared_ui::cursor::Cursor;
use std::{fs, sync::mpsc};

struct Host {
    now: Instant,
    timer: Option<Instant>,
    redraws: usize,
    wakes: mpsc::Receiver<()>,
    root: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl InputHost for Host {
    #[cfg(feature = "a11y")]
    fn accessibility_accepts(&self, _: accesskit::NodeId) -> bool {
        false
    }
    fn now(&self) -> Instant {
        self.now
    }
    fn size(&self) -> (f32, f32) {
        (1280., 800.)
    }
    fn focused(&self) -> bool {
        true
    }
    fn mods(&self) -> Mods {
        Mods::default()
    }
    fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static {
        |_| panic!("unexpected dispatch")
    }
    fn address_input(&mut self, _: &mut AddressBar, _: &Event) -> (bool, Option<Action>) {
        (false, None)
    }
    fn schedule_address(&mut self, _: &AddressBar) {}
    fn request_redraw(&mut self, _: Rect) {
        self.redraws += 1;
    }
    fn request_redraw_all(&mut self) {
        self.redraws += 1;
    }
    fn cancel_ime_composition(&mut self) {}
    fn clear_ime_focus(&mut self) {}
    fn set_cursor(&mut self, _: Cursor) {}
    fn set_dark(&mut self, _: bool) {}
    fn timer_at(&mut self, name: &str, at: Instant) {
        if name == "initial-paint" {
            assert!(self.timer.replace(at).is_none(), "deadline rearmed");
        }
    }
    fn cancel_timer(&mut self, name: &str) {
        if name == "initial-paint" {
            self.timer = None;
        }
    }
}

fn start(label: &str, missing: bool) -> (Host, MdfileApp) {
    start_with_filter(label, missing, "")
}

fn start_with_filter(label: &str, missing: bool, filter: &str) -> (Host, MdfileApp) {
    start_with_delay(label, missing, filter, Duration::ZERO)
}

fn start_with_delay(
    label: &str,
    missing: bool,
    filter: &str,
    preparation: Duration,
) -> (Host, MdfileApp) {
    let root = std::env::temp_dir().join(format!("mdfile-paint-{label}-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let (tx, wakes) = mpsc::channel();
    let mut host = Host {
        now: Instant::now(),
        timer: None,
        redraws: 0,
        wakes,
        root,
    };
    for i in 0..6 {
        fs::write(host.root.join(i.to_string()), []).unwrap();
    }
    let mut app = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(host.now, false),
        RunOptions {
            start_folder: Some(if missing {
                host.root.join("missing")
            } else {
                host.root.clone()
            }),
            ..Default::default()
        },
        Arc::new(AtomicI32::new(0)),
    );
    let mut pane = real_pane_listing(&NetServices::default(), move || {
        let _ = tx.send(());
    });
    // One slot forces multiple drains before completion, independent of CPU speed.
    pane.set_batch_options(
        pane.batch_options()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    app.post_first_frame_started = true;
    // Simulate a long first presentation with the host still on its startup tick.
    let started = host.now + Duration::from_millis(250);
    pane.set_filter(filter, started);
    // Session initialization and navigation sample the same instant; only
    // the check after preparing the visit observes the simulated delay.
    let samples = std::cell::Cell::new(0);
    app.pane = Some(pane);
    app.start_visit_with_clock(&mut host, || {
        samples.set(samples.get() + 1);
        if samples.get() <= 2 {
            started
        } else {
            started + preparation
        }
    });
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Loading { started_at, .. } if *started_at == started
    ));
    host.now = started + preparation;
    if !preparation.is_zero() {
        return (host, app);
    }
    assert_eq!(host.timer, Some(started + Duration::from_millis(16)));
    app.route_message(&mut host, Msg::Widths);
    assert_eq!(host.redraws, 0);
    (host, app)
}

fn wake(host: &mut Host, app: &mut MdfileApp) {
    host.wakes.recv_timeout(Duration::from_secs(5)).unwrap();
    app.route_message(host, Msg::Listing);
}

#[test]
fn drains_without_postponing_and_paints_ready_or_failed_immediately() {
    for missing in [false, true] {
        let (mut host, mut app) = start(if missing { "error" } else { "ready" }, missing);
        while app.pane.as_ref().unwrap().phase().is_loading() {
            assert_eq!(host.redraws, 0);
            wake(&mut host, &mut app);
        }
        let pane = app.pane.as_ref().unwrap();
        if missing {
            assert!(matches!(pane.phase(), PanePhase::Failed(_)));
        } else {
            assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
            assert_eq!(pane.row_count(), 6);
        }
        assert_eq!(host.timer, None);
        app.initial_paint_due(&mut host);
        assert_eq!(host.redraws, 1);
    }
}

#[test]
fn slow_visit_preparation_redraws_without_arming_an_expired_timer() {
    let (host, app) = start_with_delay("overdue", false, "", Duration::from_millis(16));
    assert_eq!(host.redraws, 1);
    assert!(host.timer.is_none());
    assert!(app.initial_paint.is_none());
}

#[test]
fn stale_startup_tick_does_not_expire_deadline_and_zero_rows_still_paint() {
    // Filter every batch out. The one-slot queue keeps the scan in flight
    // through the timer's poll even if the worker runs ahead of the test.
    let (mut host, mut app) = start_with_filter("no-rows", false, "no-match");
    wake(&mut host, &mut app);
    assert_eq!(host.redraws, 0);
    host.now = host.timer.take().unwrap();
    app.initial_paint_due(&mut host);
    let pane = app.pane.as_ref().unwrap();
    assert!(matches!(pane.phase(), PanePhase::Loading { .. }));
    assert!(!pane.phase().shows_progress_line());
    assert_eq!(pane.row_count(), 0);
    assert_eq!(host.redraws, 1);
    assert!(app.initial_paint.is_none());
}

#[test]
fn deadline_releases_partial_rows_and_later_batches_paint_normally() {
    let (mut host, mut app) = start("stream", false);
    wake(&mut host, &mut app);
    assert_eq!(app.pane.as_ref().unwrap().row_count(), 1);
    assert_eq!(host.redraws, 0);
    host.now = host.timer.take().unwrap();
    app.initial_paint_due(&mut host);
    assert_eq!(host.redraws, 1);
    assert!(app.pane.as_ref().unwrap().is_provisional());
    while host.redraws == 1 {
        wake(&mut host, &mut app);
    }
    assert!(app.pane.as_ref().unwrap().is_provisional());
    assert!(host.timer.is_none());
}

#[test]
fn later_navigation_redraws_and_stale_timer_does_nothing() {
    let (mut host, mut app) = start("travel", false);
    let folder = navigation::start_folder(&host.root).unwrap();
    app.navigate(
        &mut host,
        Destination {
            folder,
            select: None,
        },
    );
    assert!(host.timer.is_none());
    app.initial_paint_due(&mut host);
    assert_eq!(host.redraws, 1);
    while host.redraws == 1 {
        wake(&mut host, &mut app);
    }
    assert!(app.pane.as_ref().unwrap().is_provisional());
}

#[test]
fn input_redraw_is_not_held_for_listing() {
    let (mut host, mut app) = start("input", false);
    let tab = Event::Key(mdshared_ui::host::KeyPress {
        name: Some(KeyName::Tab),
        mods: Mods::default(),
        repeat: false,
        text: None,
    });
    assert!(app.route_event(&mut host, &tab));
    assert!(host.redraws > 0);
}
