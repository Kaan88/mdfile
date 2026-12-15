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
        let pane = app.pane.as_mut().unwrap();
        let update = pane.poll(Instant::now());
        if update.changed {
            app.details.update(pane, update);
            app.details.layout((1280., 800.), pane.row_count());
        }
        let done = !pane.phase().is_loading();
        let deadline = pane.next_deadline().unwrap_or(end).min(end);
        app.resolve_selection();
        if done {
            return;
        }
        assert!(Instant::now() < end);
        let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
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
