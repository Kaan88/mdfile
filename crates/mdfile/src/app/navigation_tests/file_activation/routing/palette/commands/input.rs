//! Which key and which press reaches the card, and what is left of them once it closes.
use super::*;

fn held(event: Event) -> Event {
    let Event::Key(mut k) = event else {
        unreachable!()
    };
    k.repeat = true;
    Event::Key(k)
}

fn down() -> Event {
    key(KeyName::Down, Mods::default())
}

#[test]
fn a_space_after_the_word_finds_the_same_command() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-space");
    host.event(&mut app, f1());
    let all = app.commands.listed_ids();
    type_str(&mut app, &mut host, "  ");
    assert_eq!(app.commands.listed_ids(), all);
    host.event(&mut app, esc());
    for words in [
        "up",
        "back",
        "refresh",
        "new tab",
        "reload",
        "hide sidebar",
        "go to",
    ] {
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, words);
        let rows = app.commands.listed_ids();
        let selected = app.commands.selected_id();
        assert!(!rows.is_empty(), "{words}");
        type_str(&mut app, &mut host, " ");
        assert_eq!(app.commands.listed_ids(), rows, "{words}");
        assert_eq!(app.commands.selected_id(), selected, "{words}");
        host.event(&mut app, esc());
    }
    no_launch(app, calls);
}

#[test]
fn a_space_keeps_the_row_the_user_chose() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-space-row");
    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "sort");
    let first = app.commands.selected_id();
    host.event(&mut app, down());
    host.event(&mut app, down());
    let chosen = app.commands.selected_id();
    assert_ne!(chosen, first);
    // Typed, committed by an IME, and taken back.
    type_str(&mut app, &mut host, " ");
    assert_eq!(app.commands.selected_id(), chosen);
    host.event(&mut app, Event::Text(" ".into()));
    assert_eq!(app.commands.selected_id(), chosen);
    host.event(&mut app, key(KeyName::Backspace, Mods::default()));
    assert_eq!(app.commands.selected_id(), chosen);
    // A letter makes it another search, which starts at its best match.
    type_str(&mut app, &mut host, "b");
    assert_eq!(app.commands.selected_id(), first);
    host.event(&mut app, esc());

    // The same in an empty box.
    host.event(&mut app, f1());
    host.event(&mut app, down());
    let chosen = app.commands.selected_id();
    type_str(&mut app, &mut host, " ");
    assert_eq!(app.commands.selected_id(), chosen);
    no_launch(app, calls);

    // A row nobody chose stays that way: Enter does not run it.
    let (_fixture, mut app, mut host, calls) = displaced("palette-space-displaced");
    let landed = app.commands.selected_id();
    type_str(&mut app, &mut host, " ");
    assert_eq!(app.commands.selected_id(), landed);
    host.event(&mut app, enter());
    assert!(app.commands.is_open());
    no_launch(app, calls);
}

#[test]
fn spaces_between_words_count_once() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-spaces");
    for (once, twice) in [
        ("new tab", "new  tab"),
        ("select all", " select   all "),
        ("hide sidebar", "hide  sidebar"),
    ] {
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, once);
        let rows = app.commands.listed_ids();
        assert!(!rows.is_empty(), "{once}");
        host.event(&mut app, esc());
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, twice);
        assert_eq!(app.commands.listed_ids(), rows, "{twice:?}");
        host.event(&mut app, esc());
    }
    no_launch(app, calls);
}

/// "grid" in Grid view: the best match is where the user already is, so it cannot run.
fn displaced(tag: &str) -> (Fixture, MdfileApp, Host, mpsc::Receiver<PathBuf>) {
    let (fixture, mut app, mut host, _base, calls) = ready_folder(tag);
    run(&mut app, &mut host, CommandId::ViewGrid);
    paint_all(&mut app, &mut host);
    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "grid");
    paint_all(&mut app, &mut host);
    assert_eq!(app.commands.listed_ids()[0], CommandId::ViewGrid as u32);
    assert_ne!(app.commands.selected_id(), Some(CommandId::ViewGrid as u32));
    (fixture, app, host, calls)
}

fn index_of(app: &MdfileApp, id: CommandId) -> usize {
    let ids = app.commands.listed_ids();
    ids.iter().position(|&i| i == id as u32).unwrap()
}

#[test]
fn the_first_down_lands_on_the_highlighted_row() {
    let (_fixture, mut app, mut host, calls) = displaced("palette-first-down");
    let landed = app.commands.selected_id();
    host.event(&mut app, down());
    assert_eq!(app.commands.selected_id(), landed);
    // From here on it steps as usual.
    host.event(&mut app, down());
    assert_ne!(app.commands.selected_id(), landed);
    host.event(&mut app, key(KeyName::Up, Mods::default()));
    assert_eq!(app.commands.selected_id(), landed);
    host.event(&mut app, enter());
    assert!(!app.commands.is_open());
    no_launch(app, calls);
}

#[test]
fn a_row_the_user_presses_is_chosen_even_if_the_press_ends_elsewhere() {
    let (_fixture, mut app, mut host, calls) = displaced("palette-press-chooses");
    // The highlighted row itself, and another.
    let landed = app.commands.selected_id().unwrap();
    for id in [landed, CommandId::GridLarge as u32] {
        let ids = app.commands.listed_ids();
        let row = app
            .commands
            .row_rect(ids.iter().position(|&i| i == id).unwrap());
        let field = app.commands.field_rect();
        host.event(&mut app, press(row.cx(), row.cy(), Button::Left));
        host.event(&mut app, release(field.cx(), field.cy(), Button::Left));
        assert!(app.commands.is_open());
        assert_eq!(app.commands.selected_id(), Some(id));
        // Listing the rows again does not take the choice back.
        let update = DriveUpdate::disconnected('Q').unwrap();
        app.on_drives_changed_for_palette(&mut host, &update);
        assert_eq!(app.commands.selected_id(), Some(id));
        host.event(&mut app, enter());
        assert!(!app.commands.is_open(), "{id}");
        paint_all(&mut app, &mut host);
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, "grid");
        paint_all(&mut app, &mut host);
    }
    assert_eq!(app.details.grid_size(), Size::Large);

    // A press on the box or on a row that cannot run chooses nothing.
    for at in [
        app.commands.field_rect(),
        app.commands.row_rect(index_of(&app, CommandId::ViewGrid)),
    ] {
        click_at(&mut app, &mut host, at.cx(), at.cy());
        paint_all(&mut app, &mut host);
        host.event(&mut app, enter());
        assert!(app.commands.is_open());
    }
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn a_row_a_screen_reader_focuses_is_chosen() {
    use accesskit::{Action, ActionRequest, TreeId};
    for action in [Action::Focus, Action::ScrollIntoView] {
        let (_fixture, mut app, mut host, calls) =
            displaced(&format!("palette-a11y-chooses-{action:?}"));
        let results = a11y::id(&format!("{}Results", app.commands.current_author()));
        host.event(
            &mut app,
            Event::Action(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: a11y::item_id(results, CommandId::GridLarge as usize),
                data: None,
            }),
        );
        paint_all(&mut app, &mut host);
        assert_eq!(
            app.commands.selected_id(),
            Some(CommandId::GridLarge as u32)
        );
        host.event(&mut app, enter());
        assert!(!app.commands.is_open());
        assert_eq!(app.details.grid_size(), Size::Large);
        no_launch(app, calls);
    }
}

#[test]
fn enter_does_not_run_a_row_the_highlight_just_moved_back_to() {
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-moved");
    assert!(point_at(&mut app, &mut host, CommandId::ViewGrid as u32));
    app.begin_navigation(folder(base), None, Instant::now());
    app.schedule_details(&mut host);
    let landed = app.commands.selected_id();
    assert_ne!(landed, Some(CommandId::ViewGrid as u32));
    // The folder is in, but the card on screen does not show that yet when the drive news
    // that comes with this Enter lists the rows again.
    let end = Instant::now() + Duration::from_secs(5);
    while !matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. }) {
        assert!(Instant::now() < end);
        app.pane.as_mut().unwrap().poll(Instant::now());
        std::thread::yield_now();
    }
    assert_eq!(app.commands.selected_id(), landed);
    app.places.fixture_update = DriveUpdate::disconnected('Q');
    host.event(&mut app, enter());
    assert!(app.commands.is_open());
    assert_eq!(app.commands.selected_id(), Some(CommandId::ViewGrid as u32));
    assert_eq!(app.details.view(), View::Details);
    host.event(&mut app, enter());
    assert_eq!(app.details.view(), View::Grid);
    no_launch(app, calls);
}

/// The address box checks what it was given on a worker. True once it is done and has closed.
fn address_closes(app: &mut MdfileApp, host: &mut Host, within: Duration) -> bool {
    let end = Instant::now() + within;
    while app.address.active() && Instant::now() < end {
        app.route_message(host, Msg::Address);
        std::thread::sleep(Duration::from_millis(2));
    }
    !app.address.active()
}

#[test]
fn the_key_that_closed_the_card_does_nothing_more_while_held() {
    let generation = |app: &MdfileApp| app.pane.as_ref().unwrap().generation();
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-held-edit");
    let before = generation(&app);
    run(&mut app, &mut host, CommandId::GoToFolder);
    paint_all(&mut app, &mut host);
    for _ in 0..3 {
        host.event(&mut app, held(enter()));
    }
    let short = Duration::from_millis(200);
    let long = Duration::from_secs(5);
    assert!(!address_closes(&mut app, &mut host, short));
    assert_eq!(generation(&app), before);
    host.event(&mut app, enter());
    assert!(address_closes(&mut app, &mut host, long));
    no_launch(app, calls);

    // An address the user was typing, with a command that leaves it alone and with Esc.
    for close in [enter(), esc()] {
        let (_fixture, mut app, mut host, base, calls) =
            ready_folder(&format!("palette-held-draft-{}", close == esc()));
        let before = generation(&app);
        host.edit_address(&mut app);
        let child = base.join_segment("child");
        type_str(&mut app, &mut host, &child.to_path_buf().to_string_lossy());
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, "reset column");
        host.event(&mut app, close.clone());
        assert!(!app.commands.is_open());
        paint_all(&mut app, &mut host);
        for _ in 0..3 {
            host.event(&mut app, held(close.clone()));
        }
        assert!(!address_closes(&mut app, &mut host, short), "{close:?}");
        assert_eq!(generation(&app), before, "{close:?}");
        // Pressed again, the key is the address box's own.
        host.event(&mut app, enter());
        assert!(address_closes(&mut app, &mut host, long));
        settle(&mut app, &mut host);
        assert_eq!(app.address.base().as_folder(), Some(&child));
        no_launch(app, calls);
    }
}

#[test]
fn a_press_on_the_button_that_opens_nothing_leaves_enter_alone() {
    type End = fn(&mut MdfileApp, &mut Host);
    let ways: [(&str, Button, End); 6] = [
        ("elsewhere", Button::Left, |app, host| {
            host.event(app, release(700., 600., Button::Left));
        }),
        ("right", Button::Right, |app, host| {
            let r = app.command_button_rect(host.size.0).unwrap();
            host.event(app, release(r.cx(), r.cy(), Button::Right));
        }),
        ("middle", Button::Middle, |app, host| {
            let r = app.command_button_rect(host.size.0).unwrap();
            host.event(app, release(r.cx(), r.cy(), Button::Middle));
        }),
        ("lost", Button::Left, |app, host| {
            let button = Button::Left;
            host.event(app, Event::PressLost { button });
        }),
        ("esc", Button::Left, |app, host| {
            host.event(app, esc());
            host.event(app, release(700., 600., Button::Left));
        }),
        ("enter", Button::Left, |app, host| {
            // The key that ends the press does no more than that, held down or not.
            host.event(app, enter());
            host.event(app, held(enter()));
            host.event(app, release(700., 600., Button::Left));
        }),
    ];
    for (tag, button, end) in ways {
        let (_fixture, mut app, mut host, base, calls) =
            ready_folder(&format!("palette-button-{tag}"));
        host.click(&mut app, 0, 1);
        paint_all(&mut app, &mut host);
        let r = app.command_button_rect(host.size.0).unwrap();
        host.event(&mut app, press(r.cx(), r.cy(), button));
        end(&mut app, &mut host);
        assert!(!app.commands.is_open() && !app.commands.busy());
        paint_all(&mut app, &mut host);
        assert_eq!(app.address.base().as_folder(), Some(&base), "{tag}");
        host.event(&mut app, enter());
        settle(&mut app, &mut host);
        assert_eq!(
            app.address.base().as_folder(),
            Some(&base.join_segment("child")),
            "{tag}"
        );
        no_launch(app, calls);
    }
}

#[test]
fn a_press_on_the_button_that_opens_nothing_leaves_the_focus_alone() {
    for from in ["sidebar", "address"] {
        for button in [Button::Right, Button::Middle, Button::Left] {
            let (_fixture, mut app, mut host, base, calls) =
                ready_folder(&format!("palette-button-{from}-{button:?}"));
            // A file is selected, so an Enter that reached the rows would open it.
            host.click(&mut app, 2, 1);
            paint_all(&mut app, &mut host);
            let child = base.join_segment("child");
            if from == "sidebar" {
                host.event(
                    &mut app,
                    key(
                        KeyName::F(6),
                        Mods {
                            shift: true,
                            ..Mods::default()
                        },
                    ),
                );
                assert_eq!(app.region(), Region::Sidebar);
            } else {
                host.edit_address(&mut app);
                type_str(&mut app, &mut host, &child.to_path_buf().to_string_lossy());
            }
            paint_all(&mut app, &mut host);
            let before = (app.region(), app.address.active(), app.details_disarmed);
            let r = app.command_button_rect(host.size.0).unwrap();
            host.event(&mut app, press(r.cx(), r.cy(), button));
            // The left button is let go elsewhere; the others open nothing anyway.
            let x = if button == Button::Left {
                r.cx() - 200.
            } else {
                r.cx()
            };
            host.event(&mut app, release(x, r.cy(), button));
            paint_all(&mut app, &mut host);
            assert!(!app.commands.is_open() && !app.commands.busy());
            let after = (app.region(), app.address.active(), app.details_disarmed);
            assert_eq!(after, before, "{from} {button:?}");
            host.event(&mut app, enter());
            assert!(!app.tabs.file_pending, "{from} {button:?}");
            if from == "address" {
                assert!(address_closes(&mut app, &mut host, Duration::from_secs(5)));
                settle(&mut app, &mut host);
                assert_eq!(app.address.base().as_folder(), Some(&child));
            }
            no_launch(app, calls);
        }
    }
}

#[test]
fn a_file_waits_for_the_user_after_every_way_the_card_closes() {
    // Closed with nothing run: only the closing itself can hold the file back.
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-file-esc");
    host.click(&mut app, 2, 1);
    paint_all(&mut app, &mut host);
    host.event(&mut app, f1());
    host.event(&mut app, esc());
    assert!(!app.details_disarmed);
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    no_launch(app, calls);

    // A command that selects the file itself.
    let (fixture, mut app, mut host, base, calls) = ready_folder("palette-file-select");
    fs::write(fixture.0.join("sub/only.txt"), []).unwrap();
    go(&mut app, &mut host, base.join_segment("sub"));
    host.event(&mut app, key(KeyName::Home, Mods::default()));
    paint_all(&mut app, &mut host);
    run(&mut app, &mut host, CommandId::SelectAll);
    paint_all(&mut app, &mut host);
    assert_eq!(app.details.selection().single(), Some(0));
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    no_launch(app, calls);
}

#[test]
fn a_selection_made_by_name_takes_enter() {
    let (fixture, mut app, mut host, base, calls) = ready_folder("palette-select-enter");
    fs::create_dir(fixture.0.join("sub/inner")).unwrap();
    let sub = base.join_segment("sub");
    go(&mut app, &mut host, sub.clone());
    host.event(&mut app, key(KeyName::Home, Mods::default()));
    paint_all(&mut app, &mut host);
    app.details_disarmed = true;
    run(&mut app, &mut host, CommandId::SelectAll);
    paint_all(&mut app, &mut host);
    host.event(&mut app, enter());
    settle(&mut app, &mut host);
    assert_eq!(
        app.address.base().as_folder(),
        Some(&sub.join_segment("inner"))
    );
    no_launch(app, calls);
}

#[test]
fn alt_gr_a_selects_nothing() {
    for view in [CommandId::ViewDetails, CommandId::ViewGrid] {
        let (_fixture, mut app, mut host, _base, calls) =
            ready_folder(&format!("palette-altgr-{view:?}"));
        host.event(&mut app, chord(view));
        paint_all(&mut app, &mut host);
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        host.event(
            &mut app,
            key(KeyName::Char('a'), Mods { alt: true, ..ctrl }),
        );
        assert!(app.details.selection().is_empty(), "{view:?}");
        host.event(&mut app, key(KeyName::Char('a'), ctrl));
        assert!(!app.details.selection().is_empty(), "{view:?}");
        no_launch(app, calls);
    }
}
