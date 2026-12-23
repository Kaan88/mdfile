use super::*;
use crate::details::tests::{Fixture, finish};
use mdfile_core::{
    listing::{
        CompactView, FolderReader, ListingError, PaneListing, ReadHandle, ReaderEvent, ReaderId,
        Snapshot, real::RealFolderWatcher,
    },
    location::Location,
};
use mdshared_app::dirlist::{BatchOptions, ViewJob};
use mdshared_text::Bitmap;
use mdshared_ui::{gfx::Gfx, host::KeyPress};
use std::fs;

fn share() -> Location {
    FolderPath::new(PathRoot::unc("nas", "media"), vec![]).into()
}

#[test]
fn explicit_recovery_uses_worker_deadline_and_shared_quarantine() {
    let mut pages = Pages::default();
    let now = Instant::now();
    let net = NetServices::default();
    let places = Places::default();
    net.reachability().record_timeout_location(&share(), now);
    let request = Recovery::Explorer(share().as_folder().unwrap().clone());
    assert!(
        pages
            .start_recovery(&net, &places, request, now, || panic!("quarantined"))
            .is_err()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let at = pages
        .start_recovery(&net, &places, Recovery::NetworkSettings, now, move || {
            tx.send(()).unwrap()
        })
        .unwrap();
    assert_eq!(at, now + net.config().stat_deadline);
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let SlotPoll::Ready(_, Err(fake)) = pages.worker.poll_io(now) else {
        panic!("missing dispatch")
    };
    assert_eq!(fake.to_string(), "fake: NetworkSettings");
    assert!(net.reachability().check_location(&share(), now).is_some());
    let root = Fixture::new("fake-explorer");
    let folder = navigation::start_folder(&root.0).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    pages
        .start_recovery(
            &net,
            &places,
            Recovery::Explorer(folder.clone()),
            now,
            move || tx.send(()).unwrap(),
        )
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        pages.recovery_result(now).unwrap(),
        format!("Could not open: fake: Explorer({folder:?})")
    );
}

struct Reader(Option<io::Error>);
impl FolderReader for Reader {
    type Read = Self;
    fn start_read(&mut self, _: &FolderPath, _: BatchOptions, _: CompactView) -> io::Result<Self> {
        Ok(Self(self.0.take()))
    }
    fn prepare(&self, _: &Snapshot, _: CompactView) -> io::Result<ViewJob> {
        unreachable!()
    }
}
impl ReadHandle for Reader {
    fn id(&self) -> ReaderId {
        ReaderId::new(1)
    }
    fn take_events(&mut self) -> Vec<ReaderEvent> {
        self.0
            .take()
            .map(|e| ReaderEvent::Complete {
                id: self.id(),
                result: Err(e),
            })
            .into_iter()
            .collect()
    }
    fn cancel(&mut self) {}
}

fn key(name: KeyName) -> Event {
    Event::Key(KeyPress {
        name: Some(name),
        repeat: false,
        text: None,
        mods: Mods::default(),
    })
}

#[cfg(windows)]
#[test]
fn dropped_share_keeps_scan_stamp_and_blocks_row_activation() {
    use mdfile_core::net::MappedDriveTable;
    let root = Fixture::new("page-watch");
    for i in 0..64 {
        fs::create_dir(root.0.join(format!("visible-{i}"))).unwrap();
    }
    let folder = navigation::start_folder(&root.0).unwrap();
    let PathRoot::Drive(letter) = *folder.root() else {
        panic!("local fixture required")
    };
    let drives = Arc::new(MappedDriveTable::new());
    let net = NetServices::with_classifier(drives.clone());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut pane = real_pane_listing(&net, move || {
        let _ = tx.try_send(());
    });
    let mut s = Skin::look_a();
    s.sidebar_w = 375.;
    let mut app = MdfileApp::new(
        s,
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    pane.navigate(folder.into(), Instant::now());
    finish(&mut app.details, &mut pane, &rx);
    app.pages.observe(&pane);
    let stamp = app.pages.scan.unwrap();
    app.details.reveal(0);
    app.details.route_input(
        &mut pane,
        &key(KeyName::Enter),
        Mods::default(),
        Instant::now(),
    );
    let queued = app.details.take_open().unwrap();
    drives.set_remote_unknown(letter);
    let update = pane.handle_watch_report(
        pane.generation(),
        vec![mdshared_app::dirwatch::Signal::Lost],
        stamp.0 + Duration::from_secs(10),
    );
    app.pages.observe(&pane);
    app.details.update(&pane, update);
    assert_eq!(app.pages.scan, Some(stamp));
    assert!(!queued.matches(&pane, Some(0)));
    assert_eq!(kind(&pane), Some(Kind::Lost));
    assert_eq!(pane.row_count(), 64);
    app.pane = Some(pane);
    let mut image = Bitmap::new(640, 420);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.);
    app.draw_page(&mut p, (640., 420.), true, Instant::now());
    let page = &app.pages.painted.as_ref().unwrap().1;
    assert!(page.status.starts_with("64 items · as of "));
    let (command, rect) = page.buttons[0];
    assert_eq!(command, Retry);
    assert!(rect.x >= s.sidebar_w && rect.right() <= 640.);
    assert_eq!(app.details.pane_rect((640., 420.)).x, s.sidebar_w);
    assert!(app.page_blocks_details());
    assert!(!app.route_to_details(&key(KeyName::Enter)));
    assert_eq!(app.pages.input(&key(KeyName::Enter)), None);
    app.pages.input(&key(KeyName::Tab));
    assert_eq!(app.pages.input(&key(KeyName::Enter)), Some(Retry));
    let inspect = |app: &mut MdfileApp, event: Event| {
        assert!(app.route_to_details(&event));
        let effect = app
            .details_input(&event, Mods::default(), Instant::now(), true)
            .unwrap();
        app.inspect_input(&event, effect.accepted);
    };
    let over = Event::PointerMove {
        x: rect.cx(),
        y: rect.cy(),
    };
    assert!(app.inspect_input(&over, false));
    assert!(!app.inspect_input(&over, false));
    assert!(app.inspect_input(&Event::PointerLeave, false));
    inspect(&mut app, Event::PointerMove { x: 450., y: 180. });
    inspect(
        &mut app,
        Event::Wheel {
            dx: 0.,
            dy: -280.,
            precise: false,
        },
    );
    inspect(&mut app, key(KeyName::End));
    assert_eq!(app.details.selection().cursor(), Some(63));
    inspect(&mut app, key(KeyName::Home));
    assert_eq!(app.details.selection().cursor(), Some(0));
    inspect(
        &mut app,
        Event::Press {
            x: 630.,
            y: 163.,
            button: Button::Left,
            clicks: 1,
        },
    );
    assert!(app.details.captured());
    inspect(&mut app, Event::PointerMove { x: 630., y: 345. });
    inspect(
        &mut app,
        Event::Release {
            x: 630.,
            y: 345.,
            button: Button::Left,
        },
    );
    assert!(!app.details.captured());
    inspect(
        &mut app,
        Event::Press {
            x: 420.,
            y: 180.,
            button: Button::Left,
            clicks: 2,
        },
    );
    inspect(
        &mut app,
        Event::Release {
            x: 420.,
            y: 180.,
            button: Button::Left,
        },
    );
    assert!(app.details.take_open().is_none());
    #[cfg(feature = "a11y")]
    {
        let list = a11y::id("Details.Items");
        let nodes = |app: &MdfileApp| {
            let mut tree = a11y::Tree::new(a11y::id("window"));
            tree.begin();
            let focus = app.build_nodes(&mut tree, "fixture", 1.);
            let update = tree.end(focus);
            for author in ["Details.NextPage", "Details.PreviousPage"] {
                let button = &update
                    .nodes
                    .iter()
                    .find(|n| n.0 == a11y::id(author))
                    .unwrap()
                    .1;
                assert_eq!(button.role(), accesskit::Role::Button);
                assert!(button.is_disabled() || button.supports_action(accesskit::Action::Click));
            }
            let items = &update.nodes.iter().find(|n| n.0 == list).unwrap().1;
            assert_eq!(items.size_of_set(), Some(64));
            assert!(items.children().len() < 16);
            let status = &update
                .nodes
                .iter()
                .find(|n| n.0 == a11y::id("Listing.RecoveryStatus"))
                .unwrap()
                .1;
            assert_eq!(status.live(), Some(accesskit::Live::Polite));
            (
                items.children().to_vec(),
                status.label().unwrap().to_string(),
            )
        };
        let before = nodes(&app).0;
        let action = |target_node, action| {
            Event::Action(accesskit::ActionRequest {
                target_tree: accesskit::TreeId::ROOT,
                target_node,
                action,
                data: None,
            })
        };
        app.pages.input(&key(KeyName::Tab));
        inspect(
            &mut app,
            action(a11y::id("unknown"), accesskit::Action::Click),
        );
        inspect(&mut app, action(list, accesskit::Action::ScrollUp));
        assert_eq!(app.pages.focused, Some(Retry));
        let after = nodes(&app).0;
        assert_ne!(before, after);
        let revision = app.details.input_revision();
        app.details_disarmed = true;
        inspect(
            &mut app,
            action(a11y::id("Details.NextPage"), accesskit::Action::Click),
        );
        assert_ne!(nodes(&app).0, after);
        inspect(
            &mut app,
            action(a11y::id("Details.PreviousPage"), accesskit::Action::Click),
        );
        assert_eq!(nodes(&app).0, after);
        assert!(app.details_disarmed);
        assert_eq!(app.details.input_revision(), revision);
        assert_eq!(app.pages.focused, Some(Retry));
        inspect(&mut app, action(after[0], accesskit::Action::Focus));
        assert!(!app.details_disarmed);
        assert_eq!(app.pages.focused, None);
        assert!(app.details.take_open().is_none());
        app.toast = Some("Could not open: test".into());
        assert_eq!(nodes(&app).1, "Could not open: test");
        app.toast = None;
    }
    for (i, (x, y)) in [(630., 163.), (397., 385.), (630., 163.), (397., 385.)]
        .into_iter()
        .enumerate()
    {
        let pane = app.pane.as_mut().unwrap();
        let mut now = Instant::now();
        if i > 0 {
            app.details
                .route_input(pane, &key(KeyName::Tab), Mods::default(), now);
            #[cfg(feature = "a11y")]
            {
                let mut tree = a11y::Tree::new(a11y::id("window"));
                tree.begin();
                assert_eq!(
                    app.details.nodes(&mut tree, Some(pane)).1,
                    a11y::id("Details.Name")
                );
            }
            net.reachability()
                .record_timeout_location(pane.target_location().unwrap(), now);
            pane.refresh_visible(now);
            app.pages.observe_transition(pane, &mut app.details);
            let expiry = now + Duration::from_secs(30);
            assert_eq!(app.draw_page(&mut p, (640., 420.), true, now), Some(expiry));
            #[cfg(feature = "a11y")]
            {
                let mut tree = a11y::Tree::new(a11y::id("window"));
                tree.begin();
                let (_, focus) = app.focused_view().nodes(&mut tree, app.home());
                assert_ne!(focus, a11y::id("Details.Name"));
            }
            inspect(&mut app, key(KeyName::End));
            assert_eq!(app.details.selection().cursor(), Some(63));
            now = expiry;
        }
        app.pane.as_mut().unwrap().refresh_visible(now);
        app.draw_page(&mut p, (640., 420.), true, now);
        assert!(
            app.pages
                .painted
                .as_ref()
                .unwrap()
                .1
                .status
                .ends_with("Reconnecting…")
        );
        inspect(&mut app, key(KeyName::Home));
        inspect(
            &mut app,
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks: 1,
            },
        );
        assert!(app.details.captured());
        finish(&mut app.details, app.pane.as_mut().unwrap(), &rx);
        assert_eq!(app.pane.as_ref().unwrap().row_count(), 64);
        let release = Event::Release {
            x,
            y,
            button: Button::Left,
        };
        if i < 2 {
            assert!(!app.route_to_details(&release));
        }
        assert!(
            !app.details.captured(),
            "release belongs to the stale banner"
        );
        app.draw_page(&mut p, (640., 420.), true, now);
        if i >= 2 {
            inspect(&mut app, release);
        }
        assert!(!app.details.captured());
        assert!(!app.page_blocks_details());
    }
}

#[test]
fn joined_pages_production_classifier_scopes_discovery_and_confirmed_mappings() {
    use mdfile_core::sidebar::{DriveUpdate, Kind as DriveKind, Volume};
    let mut app = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    let net = app.state.process.caches.net.clone();
    let now = Instant::now();
    let root = Location::from(FolderPath::new(PathRoot::Drive('Z'), vec![]));
    let mut pane = PaneListing::with_reachability(
        Reader(None),
        RealFolderWatcher::new(|| panic!("unexpected watch")),
        net.reachability().clone(),
    );
    app.address.start(|| panic!("no live lookup"));
    if cfg!(windows) {
        let held: Vec<_> = (0..net.config().max_ops_per_server)
            .map(|_| net.acquire(&root, OpKind::Stat, now).unwrap())
            .collect();
        assert!(app.address.submit_for_test(r"Z:\").is_none());
        assert!(
            net.acquire(
                &Location::from(FolderPath::new(PathRoot::Drive('X'), vec![])),
                OpKind::Stat,
                now
            )
            .is_ok()
        );
        app.address.blur();
        drop(held);
    }
    let mut update = DriveUpdate::disconnected('Y').unwrap();
    let mut mapping = Volume::fast(r"Z:\".into(), DriveKind::Network);
    mapping.remote_target = Some(r"\\nas\media".into());
    mapping.identity_confirmed = true;
    update.rows.push(mapping);
    update
        .rows
        .push(Volume::fast(r"C:\".into(), DriveKind::Fixed));
    app.places.classifier.install(&update);
    assert_eq!(
        net.reachability().server_key(&root),
        net.reachability().server_key(&share())
    );
    for (text, error, button) in [
        (r"C:\denied\", io::ErrorKind::PermissionDenied, Explorer),
        (r"Z:\", io::ErrorKind::NetworkUnreachable, Settings),
    ] {
        let Some(Action::Navigate(dest)) = app.address.submit_for_test(text) else {
            panic!("probe instead of direct visit: {text}")
        };
        pane.reader_mut().0 = Some(io::Error::new(error, "fixture failure"));
        pane.navigate(dest.folder.into(), now);
        pane.poll(now);
        let page = Page::new(
            pane.phase(),
            classify(pane.phase(), true).unwrap(),
            0,
            "",
            false,
            false,
        );
        assert_eq!(page.system, "fixture failure");
        assert!(page.buttons.iter().any(|b| b.0 == button));
        app.address.blur();
    }
    assert!(net.reachability().check_location(&share(), now).is_some());
}

#[test]
fn deadlines_and_denial_use_the_live_listing_model() {
    let mut pane = PaneListing::new(
        Reader(None),
        RealFolderWatcher::new(|| panic!("unexpected watcher")),
    );
    let start = Instant::now();
    let mut address = AddressBar::new(
        Skin::look_a(),
        NetServices::with_classifier(Arc::new(mdfile_core::net::MappedDriveTable::new())),
    );
    let Some(Action::Navigate(dest)) = address.submit_for_test(r"\\nas\media") else {
        panic!("share root must bypass stat")
    };
    pane.navigate(dest.folder.into(), start);
    for (ms, expected) in [
        (149, Kind::Quiet),
        (150, Kind::Progress),
        (1999, Kind::Progress),
        (2000, Kind::Connecting),
        (14999, Kind::Connecting),
        (15000, Kind::Failed),
    ] {
        pane.poll(start + Duration::from_millis(ms));
        assert_eq!(classify(pane.phase(), true), Some(expected));
    }
    let timeout = Page::new(pane.phase(), Kind::Failed, 0, "", true, false);
    assert!(timeout.system.contains("15 seconds"));
    assert_eq!(
        timeout.buttons.iter().map(|b| b.0).collect::<Vec<_>>(),
        [Retry, Back, Settings]
    );
    pane.reader_mut().0 = Some(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Permission refused by fixture",
    ));
    let later = start + Duration::from_secs(60);
    address.blur();
    let Some(Action::Navigate(dest)) = address.submit_for_test(r"C:\fixture\") else {
        panic!("directory must bypass stat")
    };
    pane.navigate(dest.folder.into(), later);
    pane.poll(later);
    let denied = Page::new(pane.phase(), Kind::Failed, 0, "", false, false);
    assert_eq!(denied.system, "Permission refused by fixture");
    assert_eq!(
        denied.buttons.iter().map(|b| b.0).collect::<Vec<_>>(),
        [Retry, Explorer]
    );
    let mut pages = Pages {
        painted: Some((pane.generation(), denied)),
        ..Default::default()
    };
    pages.input(&key(KeyName::Tab));
    pages.input(&key(KeyName::Right));
    assert_eq!(pages.input(&key(KeyName::Enter)), Some(Explorer));
    pages.cancel();
    assert_eq!(pages.input(&key(KeyName::Enter)), None);
}

#[test]
fn empty_and_filtered_are_distinct_and_require_explicit_focus() {
    let root = Fixture::new("empty-page");
    let (mut pane, rx) = root.pane();
    let mut details = Details::new(Skin::look_a());
    finish(&mut details, &mut pane, &rx);
    assert_eq!(kind(&pane), Some(Kind::Empty));
    let mut page = Page::new(pane.phase(), Kind::Empty, 0, "", false, false);
    assert_eq!(page.heading, "This folder is empty.");
    page.buttons[0].1 = Rect::new(250., 200., 150., 28.);
    let mut pages = Pages {
        painted: Some((pane.generation(), page)),
        ..Default::default()
    };
    assert_eq!(pages.input(&key(KeyName::Enter)), None);
    pages.input(&key(KeyName::Tab));
    assert_eq!(pages.input(&key(KeyName::Space)), Some(Explorer));
    pane.navigate(
        navigation::start_folder(&root.0).unwrap().into(),
        Instant::now(),
    );
    assert!(!pages.matches(&pane));
    assert_eq!(
        Page::new(
            &PanePhase::Ready { location: share() },
            Kind::Empty,
            0,
            "",
            false,
            true
        )
        .heading,
        "No visible items"
    );
}

#[test]
fn mockup_17_painter_and_actions() {
    let root = Fixture::new("lost-page");
    let output = std::env::var_os("MDFILE_PAGES_SPECIMEN");
    for name in ["Films", "Müzik", "Series", "Photos archive"] {
        fs::create_dir(root.0.join(name)).unwrap();
    }
    for (name, kb) in [("holiday-video.mp4", 418204), ("subtitles-ep04.tr.srt", 61)] {
        fs::File::create_new(root.0.join(name))
            .unwrap()
            .set_len(if output.is_some() { kb * 1024 } else { 0 })
            .unwrap();
    }
    let (mut pane, rx) = root.pane();
    let s = Skin::look_a();
    let mut d = Details::new(s);
    finish(&mut d, &mut pane, &rx);
    let now = Instant::now();
    let mut gfx = Gfx::new();
    let size = (1280., 800.);
    let err = ListingError::from_io(
        share(),
        &io::Error::new(
            io::ErrorKind::NetworkUnreachable,
            "The network path was not found. (0x80070035)",
        ),
        true,
    );
    for (name, phase) in [
        (
            "connecting",
            PanePhase::Loading {
                target: share(),
                stage: LoadStage::Connecting,
                started_at: now,
            },
        ),
        ("offline", PanePhase::Failed(err)),
        (
            "lost",
            PanePhase::Disconnected {
                location: share(),
                since: now,
            },
        ),
        (
            "denied",
            PanePhase::Failed(ListingError::from_io(
                share(),
                &io::Error::new(io::ErrorKind::PermissionDenied, "Access is denied."),
                true,
            )),
        ),
        ("empty", PanePhase::Ready { location: share() }),
    ] {
        let kind = classify(&phase, true).unwrap();
        let page = Page::new(&phase, kind, 6, "19:42", true, false);
        let mut pages = Pages {
            painted: Some((pane.generation(), page)),
            ..Default::default()
        };
        for pal in [LIGHT, DARK] {
            for scale in [1., 1.25, 1.5] {
                let mut image = Bitmap::new((1280. * scale) as _, (800. * scale) as _);
                let mut p = Painter::new(&mut image, &mut gfx, scale);
                p.fill(Rect::new(0., 0., size.0, size.1), pal.page);
                let lost = kind == Kind::Lost;
                d.layout_below(
                    size,
                    if lost { 6 } else { 0 },
                    if lost { s.page_banner } else { 0. },
                );
                let status = &pages.painted.as_ref().unwrap().1.status;
                d.draw(
                    &mut p,
                    &pal,
                    lost.then_some(&pane),
                    false,
                    Some(if kind == Kind::Empty {
                        "0 items"
                    } else {
                        status
                    }),
                );
                pages.paint(&mut p, &pal, s, d.pane_rect(size), true);
                if let Some(dir) = &output {
                    let path = PathBuf::from(dir).join(format!(
                        "{name}-{}-{}.png",
                        if pal.dark { "dark" } else { "light" },
                        (scale * 100.) as u32
                    ));
                    image.write_png(&path).unwrap();
                }
            }
        }
        for (cmd, r) in pages.painted.as_ref().unwrap().1.buttons.clone() {
            assert!(r.x >= 240. && r.right() <= 1280. && r.h == 28.);
            let press = Event::Press {
                x: r.cx(),
                y: r.cy(),
                button: Button::Left,
                clicks: 1,
            };
            let release = Event::Release {
                x: r.cx(),
                y: r.cy(),
                button: Button::Left,
            };
            assert_eq!(pages.input(&release), None);
            pages.input(&press);
            pages.blur();
            assert_eq!(pages.input(&release), None);
            pages.input(&press);
            assert_eq!(pages.input(&release), Some(cmd));
            #[cfg(feature = "a11y")]
            {
                let mut tree = a11y::Tree::new(a11y::id("Listing.Page"));
                let (_, focus) = pages.nodes(&mut tree, a11y::id("Listing.Page")).unwrap();
                tree.end(focus);
                let id = button_id(pane.generation(), kind, cmd);
                assert!(tree.accepts(id));
                assert!(!tree.accepts(a11y::id("Details.Items")));
                let click = Event::Action(accesskit::ActionRequest {
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: id,
                    action: accesskit::Action::Click,
                    data: None,
                });
                assert_eq!(pages.input(&click), Some(cmd));
            }
            pages.blur();
        }
        if name == "denied" {
            let mut narrow = s;
            narrow.sidebar_w = 375.;
            let pane = Details::new(narrow).pane_rect((640., 420.));
            for scale in [1., 1.25, 1.5] {
                let mut image = Bitmap::new((640. * scale) as _, (420. * scale) as _);
                let mut p = Painter::new(&mut image, &mut gfx, scale);
                pages.paint(&mut p, &LIGHT, narrow, pane, false);
                let buttons = &pages.painted.as_ref().unwrap().1.buttons;
                assert_eq!(
                    buttons.iter().map(|b| b.0).collect::<Vec<_>>(),
                    [Retry, Back, Explorer]
                );
                assert!(
                    buttons
                        .windows(2)
                        .all(|pair| pair[0].1.bottom() < pair[1].1.y)
                );
                let note_top = buttons.last().unwrap().1.bottom() + s.page_gap;
                // Count actual ink, since the wrap can change with font metrics.
                let width = (640. * scale) as usize;
                let last = (0..(pane.bottom() * scale).floor() as usize)
                    .rev()
                    .find(|y| {
                        let start = (width * y + (pane.cx() * scale) as usize) * 4;
                        let end = (width * (y + 1) - 2) * 4;
                        image.pixels[start..end]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|pixel| pixel[..3] != image.pixels[end..end + 3])
                    })
                    .unwrap() as f32
                    / scale;
                assert!(
                    last > note_top + s.secondary_size * 1.25 && last <= pane.bottom() - s.page_gap,
                    "last ink at {last}, note starts at {note_top}"
                );
                if let Some(dir) = &output {
                    image
                        .write_png(
                            &PathBuf::from(dir)
                                .join(format!("denied-narrow-{}.png", (scale * 100.) as u32)),
                        )
                        .unwrap();
                }
            }
        }
    }
}
