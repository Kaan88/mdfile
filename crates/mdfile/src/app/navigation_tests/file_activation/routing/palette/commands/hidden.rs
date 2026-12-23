//! Hidden items: the window's setting, and folders that show them for one visit.
use super::*;
use mdfile_core::{completion::FileTarget, location::PathRoot};

const TOGGLE: CommandId = CommandId::ToggleHidden;

fn shown(app: &MdfileApp) -> bool {
    app.pane.as_ref().unwrap().show_hidden()
}

fn toggle(app: &mut MdfileApp, host: &mut Host) {
    host.event(app, chord(TOGGLE));
}

fn start_load(app: &mut MdfileApp, to: &FolderPath) {
    app.begin_navigation(folder(to.clone()), None, Instant::now());
    assert!(app.pane.as_ref().unwrap().phase().is_loading());
}

/// The state the palette names in its row.
fn named(app: &mut MdfileApp, host: &mut Host) -> &'static str {
    host.event(app, f1());
    let labels = app.commands.labels();
    host.event(app, esc());
    let on = labels.contains(&"Show hidden items: on".into());
    assert_ne!(on, labels.contains(&"Show hidden items: off".into()));
    if on { "on" } else { "off" }
}

/// Goes to the hidden file in `base`. The setting stays off.
fn reveal(app: &mut MdfileApp, host: &mut Host, base: &FolderPath) {
    app.navigate(
        host,
        Destination {
            folder: base.clone(),
            select: Some(FileTarget {
                name: ".hidden".into(),
                hidden: true,
            }),
        },
    );
    settle(app, host);
    assert!(shown(app) && !app.show_hidden);
}

#[test]
fn a_cancelled_load_never_brings_back_an_older_setting() {
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-hidden-cancel");
    let (sub, child) = (base.join_segment("sub"), base.join_segment("child"));
    let rows = app.pane.as_ref().unwrap().row_count();
    for loading in [false, true] {
        toggle(&mut app, &mut host);
        settle(&mut app, &mut host);
        assert_eq!(app.pane.as_ref().unwrap().row_count(), rows + 1);
        if loading {
            start_load(&mut app, &sub);
        }
        // Off, then away again before the folder is filtered anew.
        toggle(&mut app, &mut host);
        start_load(&mut app, &child);
        host.event(&mut app, esc());
        settle(&mut app, &mut host);
        assert_eq!(app.address.base().as_folder(), Some(&base));
        assert!(!shown(&app) && !app.show_hidden, "{loading}");
        assert_eq!(app.pane.as_ref().unwrap().row_count(), rows, "{loading}");
        assert_eq!(named(&mut app, &mut host), "off");
    }
    no_launch(app, calls);
}

#[test]
fn a_cancelled_load_keeps_a_folder_shown_for_its_hidden_file() {
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-hidden-reveal");
    let sub = base.join_segment("sub");
    reveal(&mut app, &mut host, &base);
    let rows = app.pane.as_ref().unwrap().row_count();
    // Esc with nothing to cancel, then with a load.
    host.event(&mut app, esc());
    settle(&mut app, &mut host);
    assert!(shown(&app));
    start_load(&mut app, &sub);
    host.event(&mut app, esc());
    settle(&mut app, &mut host);
    assert!(shown(&app) && !app.show_hidden);
    assert_eq!(app.pane.as_ref().unwrap().row_count(), rows);

    // Another folder does not follow, and Back shows it again.
    go(&mut app, &mut host, sub.clone());
    assert!(!shown(&app));
    host.event(&mut app, chord(CommandId::Back));
    settle(&mut app, &mut host);
    assert!(shown(&app));

    // Ctrl+H ends it for good, also when the next load is cancelled.
    toggle(&mut app, &mut host);
    start_load(&mut app, &sub);
    host.event(&mut app, esc());
    settle(&mut app, &mut host);
    assert!(!shown(&app) && !app.show_hidden);
    no_launch(app, calls);
}

#[test]
fn going_up_from_a_hidden_folder_shows_it_until_the_user_says_otherwise() {
    let (fixture, mut app, mut host, base, calls) = ready_folder("palette-hidden-up");
    let dot = base.join_segment(".dot");
    fs::create_dir(fixture.0.join(".dot")).unwrap();
    hide(&fixture.0.join(".dot"));
    // Turned off while the parent is still being filtered: nothing is left to select.
    go(&mut app, &mut host, dot.clone());
    host.event(&mut app, chord(CommandId::Up));
    host.drain_until(&mut app, |app| app.hidden_reveal.is_some());
    assert_eq!(app.select_name.as_deref(), Some(".dot"));
    toggle(&mut app, &mut host);
    assert!(app.select_name.is_none() && app.hidden_reveal.is_none());
    settle(&mut app, &mut host);
    assert!(!shown(&app) && app.toast.is_none());

    go(&mut app, &mut host, dot.clone());
    host.event(&mut app, chord(CommandId::Up));
    settle(&mut app, &mut host);
    assert!(shown(&app) && !app.show_hidden);
    start_load(&mut app, &dot);
    host.event(&mut app, esc());
    settle(&mut app, &mut host);
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert!(shown(&app));
    no_launch(app, calls);
}

#[test]
fn the_setting_can_change_without_a_folder() {
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-hidden-home");
    host.event(&mut app, chord(CommandId::NewTab));
    paint_all(&mut app, &mut host);
    assert!(app.pane.is_none());
    toggle(&mut app, &mut host);
    assert!(app.show_hidden);
    assert_eq!(named(&mut app, &mut host), "on");
    run(&mut app, &mut host, TOGGLE);
    assert!(!app.show_hidden);
    assert_eq!(named(&mut app, &mut host), "off");
    toggle(&mut app, &mut host);
    app.navigate(&mut host, folder(base.clone()));
    settle(&mut app, &mut host);
    assert!(shown(&app));

    // On an error page, off and then on. The page's own retry follows too.
    app.begin_navigation(folder(base.join_segment("gone")), None, Instant::now());
    host.drain_until(&mut app, |app| {
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Failed(_))
    });
    paint_all(&mut app, &mut host);
    toggle(&mut app, &mut host);
    assert!(!app.show_hidden && !shown(&app));
    assert_eq!(named(&mut app, &mut host), "off");
    run(&mut app, &mut host, TOGGLE);
    assert!(app.show_hidden && shown(&app));
    toggle(&mut app, &mut host);
    go(&mut app, &mut host, base);
    assert!(!shown(&app));
    no_launch(app, calls);
}

#[test]
fn a_first_load_stopped_halfway_keeps_the_setting() {
    let (_fixture, mut app, _rx, base, _) = isolated("palette-hidden-first");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    app.navigate(&mut host, folder(base.clone()));
    toggle(&mut app, &mut host);
    assert!(app.show_hidden);
    app.navigate(&mut host, folder(base.join_segment("child")));
    app.cancel_navigation(Instant::now(), host.size);
    assert_eq!(named(&mut app, &mut host), "on");
    toggle(&mut app, &mut host);
    assert!(!app.show_hidden);
    assert_eq!(named(&mut app, &mut host), "off");
    no_launch(app, calls);
}

#[test]
fn a_tab_that_was_away_forgets_what_it_showed_for_one_visit() {
    // Unloaded before the setting changes, after it, or not at all.
    for unload in ["before", "after", "never"] {
        let (_fixture, mut app, mut host, base, calls) =
            ready_folder(&format!("palette-hidden-away-{unload}"));
        let unloaded = |app: &mut MdfileApp, host: &mut Host| {
            let at = app.window().next_eviction().unwrap();
            app.sync_tabs(host, at, false);
        };
        reveal(&mut app, &mut host, &base);
        go(&mut app, &mut host, base.join_segment("sub"));
        host.event(&mut app, chord(CommandId::Back));
        settle(&mut app, &mut host);
        host.event(&mut app, chord(CommandId::NewTab));
        if unload == "before" {
            unloaded(&mut app, &mut host);
        }
        toggle(&mut app, &mut host);
        toggle(&mut app, &mut host);
        assert!(!app.show_hidden);
        if unload == "after" {
            unloaded(&mut app, &mut host);
        }
        host.event(&mut app, chord(CommandId::PreviousTab));
        settle(&mut app, &mut host);
        assert_eq!(app.address.base().as_folder(), Some(&base));
        assert!(!shown(&app), "{unload}");
        host.event(&mut app, chord(CommandId::Forward));
        settle(&mut app, &mut host);
        host.event(&mut app, chord(CommandId::Back));
        settle(&mut app, &mut host);
        assert!(!shown(&app), "{unload}");
        no_launch(app, calls);
    }
}

#[test]
fn a_load_waiting_in_another_tab_takes_the_setting() {
    for unload in [false, true] {
        let (_fixture, mut app, mut host, base, calls) =
            ready_folder(&format!("palette-hidden-waiting-{unload}"));
        let sub = base.join_segment("sub");
        app.navigate(
            &mut host,
            Destination {
                folder: sub.clone(),
                select: Some(FileTarget {
                    name: ".gone".into(),
                    hidden: true,
                }),
            },
        );
        host.event(&mut app, chord(CommandId::NewTab));
        if unload {
            let at = app.window().next_eviction().unwrap();
            app.sync_tabs(&mut host, at, false);
        }
        toggle(&mut app, &mut host);
        toggle(&mut app, &mut host);
        host.event(&mut app, chord(CommandId::PreviousTab));
        settle(&mut app, &mut host);
        assert_eq!(app.address.base().as_folder(), Some(&sub));
        assert!(!shown(&app), "{unload}");
        no_launch(app, calls);
    }
}

#[test]
fn a_replaced_drive_ends_the_visit_and_keeps_the_setting() {
    let drive = || FolderPath::new(PathRoot::Drive('Q'), vec!["gone".into()]);
    for setting in [true, false] {
        // In the tab on screen, and in one that was away.
        for away in [false, true] {
            let (_fixture, mut app, mut host, _base, calls) =
                ready_folder(&format!("palette-hidden-drive-{setting}-{away}"));
            if setting {
                toggle(&mut app, &mut host);
                settle(&mut app, &mut host);
            }
            app.navigate(
                &mut host,
                Destination {
                    folder: drive(),
                    select: Some(FileTarget {
                        name: "x".into(),
                        hidden: true,
                    }),
                },
            );
            if away {
                host.event(&mut app, chord(CommandId::NewTab));
            }
            app.places.fixture_update = DriveUpdate::disconnected('Q');
            app.route_message(&mut host, Msg::Places);
            if away {
                host.event(&mut app, chord(CommandId::PreviousTab));
            }
            assert!(matches!(
                app.pane.as_ref().unwrap().phase(),
                PanePhase::Failed(_)
            ));
            // What F5 would read the folder with.
            assert_eq!(shown(&app), setting, "{away}");
            no_launch(app, calls);
        }
    }
}
