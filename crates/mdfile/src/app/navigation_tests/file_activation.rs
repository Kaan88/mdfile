//! Real committed rows, live Details input, fake worker only. Dropping the
//! controller closes the last sender after every admitted worker has returned.
use super::*;
use crate::details::Activation;
use std::io;

fn fake(app: &mut MdfileApp) -> mpsc::Receiver<PathBuf> {
    let (tx, rx) = mpsc::channel();
    app.files = OpenController::with_dispatch(move |path| {
        tx.send(path.to_owned()).unwrap();
        Err(io::ErrorKind::PermissionDenied.into())
    });
    rx
}

fn no_launch(app: MdfileApp, calls: mpsc::Receiver<PathBuf>) {
    drop(app);
    assert_eq!(
        calls.recv_timeout(Duration::from_secs(5)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

fn key(name: KeyName, mods: Mods) -> Event {
    Event::Key(KeyPress {
        name: Some(name),
        text: None,
        mods,
        repeat: false,
    })
}

fn enter() -> Event {
    key(KeyName::Enter, Mods::default())
}

fn input(app: &mut MdfileApp, event: Event) -> Option<Activation> {
    let mods = match &event {
        Event::Key(k) => k.mods,
        _ => Mods::default(),
    };
    app.details_input(&event, mods, Instant::now(), true)
        .unwrap()
        .file
}

fn reject(app: &mut MdfileApp, event: Event) {
    if let Some(intent) = input(app, event) {
        app.activate_file(intent, true, |_| {}).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn transient_reveal_and_context_selection_cannot_redirect_activation() {
    let (_fixture, mut app, _) = hidden_pending_with("files-reveal", |root| {
        for name in ["alpha", "beta"] {
            fs::write(root.join(name), []).unwrap();
        }
    });
    let calls = fake(&mut app);
    let context = |y| Event::Press {
        x: 530.,
        y,
        button: Button::Right,
        clicks: 1,
    };
    reject(&mut app, context(130.));
    assert_eq!(app.details.activation_row(), Some(0));
    reject(&mut app, enter());
    assert!(click(&mut app, 0, 1).is_none());
    finish_reveal(&mut app);
    assert_eq!(app.details.activation_row(), Some(1));
    assert_eq!(app.pane.as_ref().unwrap().row(1).unwrap().name, "alpha");
    assert!(click(&mut app, 1, 2).is_none());
    let stale = input(&mut app, enter()).unwrap();
    reject(&mut app, context(186.));
    assert_eq!(app.details.activation_row(), Some(2));
    app.activate_file(stale, true, |_| {}).unwrap();
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn history_owns_enter_across_async_completion_and_consumes_dismissal() {
    let (_fixture, mut app, _) = hidden_pending_with("files-history", |root| {
        fs::write(root.join("alpha"), []).unwrap();
    });
    let calls = fake(&mut app);
    reject(&mut app, key(KeyName::Home, Mods::default()));
    app.show_history();
    finish_reveal(&mut app);
    assert_eq!(app.details.activation_row(), Some(1));
    assert_eq!(app.route_history(&enter()), Some((Some(0), false)));
    reject(&mut app, enter());
    let dismiss = Event::Press {
        x: 530.,
        y: 158.,
        button: Button::Left,
        clicks: 1,
    };
    assert_eq!(app.route_history(&dismiss), Some((None, true)));
    app.history_menu = None;
    assert!(click(&mut app, 1, 2).is_none());
    no_launch(app, calls);
}

#[test]
fn outside_address_press_cannot_start_or_finish_a_file_double_click() {
    let (fixture, mut app, rx, base, _) = isolated("files-outside");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    for clicks in [1, 2] {
        if clicks == 2 {
            assert!(click(&mut app, 1, 1).is_none());
        }
        let event = Event::Press {
            x: 530.,
            y: 158.,
            button: Button::Left,
            clicks,
        };
        // PathBar just dismissed: inactive now but active at event entry.
        let effect = app
            .details_input(&event, Mods::default(), Instant::now(), false)
            .unwrap();
        assert!(effect.file.is_none());
        reject(
            &mut app,
            Event::Release {
                x: 530.,
                y: 158.,
                button: Button::Left,
            },
        );
        assert!(click(&mut app, 1, 2).is_none());
    }
    no_launch(app, calls);
}

fn click(app: &mut MdfileApp, row: usize, clicks: u32) -> Option<Activation> {
    let x = 530.;
    let y = 130. + row as f32 * 28.;
    let button = Button::Left;
    let intent = input(
        app,
        Event::Press {
            x,
            y,
            button,
            clicks,
        },
    );
    if intent.is_none() {
        assert!(input(app, Event::Release { x, y, button }).is_none());
    }
    intent
}

#[test]
fn file_labels_bound_and_isolate_untrusted_names() {
    let raw = format!("a\n\u{202e}\u{2069}{}😀.txt", "界".repeat(100));
    let label = open_label(raw.as_ref());
    assert_eq!(label.chars().count(), 64);
    assert!(label.starts_with("a���"));
    assert!(label.contains('…'));
    assert!(label.ends_with("😀.txt"));
    let text = open_error(&label, io::ErrorKind::NotFound.into()).to_string();
    assert!(text.contains(&format!("\u{2068}{label}\u{2069}")));
}

#[test]
fn explicit_enter_and_matched_double_click_wake_once_even_during_travel() {
    let (fixture, mut app, rx, base, _) = isolated("file-open");
    let calls = fake(&mut app);
    let file = fixture.0.join("İ & %TEMP%.txt");
    fs::write(&file, []).unwrap();
    fs::write(fixture.0.join("other.txt"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let rows = app.pane.as_ref().unwrap().listing().unwrap();
    let original = rows.row_of(&file).unwrap();
    let other = rows.row_of(&fixture.0.join("other.txt")).unwrap();
    app.details.reveal(original);
    let (wake, wakes) = mpsc::channel();
    for double in [false, true] {
        let intent = if double {
            assert!(click(&mut app, original, 1).is_none());
            click(&mut app, original, 2).unwrap()
        } else {
            input(&mut app, enter()).unwrap()
        };
        let tx = wake.clone();
        app.activate_file(intent, true, move |m| tx.send(m).unwrap())
            .unwrap();
        app.details.reveal(other);
        let again = input(&mut app, enter()).unwrap();
        let busy = app.activate_file(again, true, |_| {}).unwrap_err();
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
        assert!(busy.to_string().contains("other.txt"));
        assert!(!busy.to_string().contains("%TEMP%"));
        if double {
            app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
        }
        let Ok(Msg::FileOpen(name)) = wakes.recv_timeout(Duration::from_secs(5)) else {
            panic!("missing file wake")
        };
        assert_eq!(calls.try_recv().unwrap(), file);
        let failure = app.poll_file_error(&name).unwrap();
        assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            failure
                .to_string()
                .contains(file.file_name().unwrap().to_str().unwrap())
        );
        assert!(!failure.to_string().contains("other.txt"));
        assert!(app.files.poll().is_none());
    }
    no_launch(app, calls);
}

#[test]
fn cancellation_deselection_and_unmatched_presses_never_launch() {
    let (fixture, mut app, rx, base, _) = isolated("file-cancel");
    let calls = fake(&mut app);
    for name in ["alpha", "beta"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    app.details.reveal(1);
    reject(&mut app, key(KeyName::Space, ctrl));
    reject(&mut app, enter());
    app.details.reveal(1);
    reject(&mut app, key(KeyName::Down, ctrl));
    reject(&mut app, enter());
    reject(&mut app, key(KeyName::Char('a'), ctrl));
    reject(&mut app, enter());
    app.details.reveal(1);
    reject(&mut app, key(KeyName::Enter, ctrl));
    let Event::Key(mut repeat) = enter() else {
        unreachable!()
    };
    repeat.repeat = true;
    reject(&mut app, Event::Key(repeat));
    for cancel in [Event::Focus(false), key(KeyName::Escape, Mods::default())] {
        assert!(click(&mut app, 1, 1).is_none());
        reject(&mut app, cancel);
        assert!(click(&mut app, 1, 2).is_none());
    }
    assert!(click(&mut app, 1, 1).is_none());
    assert!(click(&mut app, 2, 2).is_none());
    // A queued Enter has no live file identity, even after type search resolves.
    reject(&mut app, Event::Text("a".into()));
    reject(&mut app, enter());
    assert!(app.details.queued_edits());
    for _ in 0..4 {
        app.advance_details(Instant::now());
    }
    assert!(!app.details.queued_edits());
    assert!(app.details.take_open().is_none());
    no_launch(app, calls);
}

#[test]
fn recheck_identity_focus_and_overlays_before_admission() {
    let (fixture, mut app, rx, base, _) = isolated("file-recheck");
    let calls = fake(&mut app);
    for name in ["alpha", "beta"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.details.reveal(1);
    let intent = input(&mut app, enter()).unwrap();
    app.activate_file(intent, false, |_| {}).unwrap();
    let intent = input(&mut app, enter()).unwrap();
    app.address.edit_for_test();
    app.activate_file(intent, true, |_| {}).unwrap();
    app.address.blur();
    let intent = input(&mut app, enter()).unwrap();
    app.show_history();
    assert!(app.history_menu.is_some());
    app.activate_file(intent, true, |_| {}).unwrap();
    app.history_menu = None;
    let intent = input(&mut app, enter()).unwrap();
    app.details.reveal(2);
    app.activate_file(intent, true, |_| {}).unwrap();
    let mut intent = input(&mut app, enter()).unwrap();
    intent.kind = mdshared_app::dirlist::Kind::Folder;
    app.activate_file(intent, true, |_| {}).unwrap();
    let stale = input(&mut app, enter()).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    reject(&mut app, enter());
    finish(&mut app, &rx);
    app.details.reveal(2);
    app.activate_file(stale, true, |_| {}).unwrap();
    no_launch(app, calls);
}

#[cfg(windows)]
#[test]
fn newly_mapped_drive_is_rejected_before_worker_admission() {
    let (fixture, mut app, rx, base, drives) = isolated("file-mapped");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("item.txt"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    app.details.reveal(1);
    let intent = input(&mut app, enter()).unwrap();
    let mdfile_core::location::PathRoot::Drive(letter) = base.root() else {
        panic!()
    };
    drives.set_remote_unknown(*letter);
    assert_eq!(
        app.activate_file(intent, true, |_| {}).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    no_launch(app, calls);
}

#[test]
fn cli_address_and_history_are_navigation_only() {
    let (fixture, mut app, rx, base, _) = isolated("file-navigation");
    let calls = fake(&mut app);
    let file = fixture.0.join("startup.txt");
    fs::write(&file, []).unwrap();
    fs::write(fixture.0.join("notes.txt"), []).unwrap();
    let options = crate::parse_options([file.into_os_string()], None, Instant::now()).unwrap();
    let start = navigation::start_folder(options.start_folder.as_deref().unwrap()).unwrap();
    app.begin_navigation(folder(start), None, Instant::now());
    finish(&mut app, &rx);
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Failed(_)
    ));
    app.begin_navigation(
        Destination {
            folder: base.clone(),
            select: Some(FileTarget {
                name: "notes.txt".into(),
                hidden: false,
            }),
        },
        None,
        Instant::now(),
    );
    finish(&mut app, &rx);
    assert_eq!(app.details.activation_row(), Some(1));
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    go(&mut app, Control::Back);
    finish(&mut app, &rx);
    app.advance_details(Instant::now());
    assert_eq!(app.details.activation_row(), Some(1));
    assert!(app.details.take_open().is_none());
    no_launch(app, calls);
}
