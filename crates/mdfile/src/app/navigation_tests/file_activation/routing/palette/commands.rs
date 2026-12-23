//! What each palette command does in a window with tabs, Details and Grid.
use super::*;
use crate::app::tabs::TabCommand;
use crate::gridview::Size;
use mdfile_core::{listing::Column, sidebar::DriveUpdate, state::TabDescriptor};

fn chord(id: CommandId) -> Event {
    let chord = mdshared_ui::keys::parse(id.shortcut()).unwrap();
    key(chord.key, chord.mods)
}

fn listed(app: &MdfileApp, id: CommandId) -> bool {
    app.commands.listed_ids().contains(&(id as u32))
}

/// Opens the card and steps to `id`. False when the row is not offered or dimmed.
fn point_at(app: &mut MdfileApp, host: &mut Host, id: u32) -> bool {
    if !app.commands.is_open() {
        host.event(app, ctrl_shift_p());
    }
    for _ in app.commands.listed_ids() {
        if app.commands.selected_id() == Some(id) {
            return true;
        }
        host.event(app, key(KeyName::Down, Mods::default()));
    }
    app.commands.selected_id() == Some(id)
}

fn run(app: &mut MdfileApp, host: &mut Host, id: CommandId) {
    assert!(point_at(app, host, id as u32), "{id:?} cannot run");
    host.event(app, enter());
    assert!(!app.commands.is_open());
}

fn can_run(app: &mut MdfileApp, host: &mut Host, id: CommandId) -> bool {
    let can = point_at(app, host, id as u32);
    assert!(listed(app, id));
    host.event(app, esc());
    can
}

fn settle(app: &mut MdfileApp, host: &mut Host) {
    host.drain_until(app, |app| {
        app.pane.as_ref().is_none_or(|p| {
            matches!(p.phase(), PanePhase::Ready { .. })
                && !p.view_pending()
                && !p.is_showing_previous()
        })
    });
    paint_all(app, host);
}

fn go(app: &mut MdfileApp, host: &mut Host, to: FolderPath) {
    app.begin_navigation(folder(to), None, Instant::now());
    settle(app, host);
}

/// What the palette and a key must agree on.
#[derive(Debug, PartialEq)]
struct Seen {
    tabs: usize,
    active: usize,
    folder: Option<String>,
    view: View,
    hidden: Option<bool>,
    sort: Option<Column>,
    selected: usize,
    sidebar: bool,
    address: bool,
    generation: Option<Generation>,
}

fn seen(app: &MdfileApp) -> Seen {
    Seen {
        tabs: app.window().tabs().len(),
        active: app.window().active_index(),
        folder: app
            .address
            .base()
            .as_folder()
            .and_then(|f| f.leaf_name())
            .map(|name| name.rsplit('-').next().unwrap().to_owned()),
        view: app.details.view(),
        hidden: app.pane.as_ref().map(|p| p.show_hidden()),
        sort: app
            .pane
            .as_ref()
            .and_then(|p| p.displayed_view())
            .map(|v| v.sort.column),
        selected: app.details.selection().len(),
        sidebar: app.details.pane_rect((1280., 800.)).x > 0.,
        address: app.address.active(),
        generation: app.pane.as_ref().map(|p| p.generation()),
    }
}

/// Three tabs and a closed one. The middle tab has history both ways and a selected folder.
fn busy_window(tag: &str) -> (Fixture, MdfileApp, Host, mpsc::Receiver<PathBuf>) {
    let (fixture, mut app, mut host, base, calls) = ready_folder(tag);
    let sub = base.join_segment("sub");
    fs::create_dir_all(fixture.0.join("sub/inner/deep")).unwrap();
    fs::write(fixture.0.join("sub/note.txt"), []).unwrap();
    go(&mut app, &mut host, sub.clone());
    go(&mut app, &mut host, sub.join_segment("inner"));
    host.event(&mut app, chord(CommandId::Back));
    settle(&mut app, &mut host);
    assert_eq!(app.address.base().as_folder(), Some(&sub));
    for _ in 0..3 {
        app.tab_command(&mut host, TabCommand::Background(base.clone()));
    }
    let last = app.window().tabs()[3].id();
    app.tab_command(&mut host, TabCommand::Close(last));
    let id = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::Reorder(id, 1));
    assert_eq!(
        (app.window().tabs().len(), app.window().active_index()),
        (3, 1)
    );
    host.click(&mut app, 0, 1);
    assert_eq!(app.details.activation_row(), Some(0));
    paint_all(&mut app, &mut host);
    (fixture, app, host, calls)
}

#[test]
fn every_printed_shortcut_does_what_its_command_does() {
    use CommandId::*;
    let ids = [
        Back,
        Forward,
        Up,
        Refresh,
        GoToFolder,
        NewTab,
        CloseTab,
        ReopenClosedTab,
        NextTab,
        PreviousTab,
        ViewDetails,
        ViewGrid,
        ToggleSidebar,
        ToggleHidden,
        SelectAll,
        OpenInNewTab,
    ];
    for id in ids {
        let mut results = Vec::new();
        for by_key in [true, false] {
            let (_fixture, mut app, mut host, calls) =
                busy_window(&format!("palette-key-{id:?}-{by_key}"));
            if id == ViewDetails {
                host.event(&mut app, chord(ViewGrid));
                paint_all(&mut app, &mut host);
            }
            let before = seen(&app);
            if by_key {
                host.event(&mut app, chord(id));
            } else {
                run(&mut app, &mut host, id);
            }
            settle(&mut app, &mut host);
            let after = seen(&app);
            if id != Refresh {
                assert_ne!(before, after, "{id:?}");
            }
            results.push(after);
            no_launch(app, calls);
        }
        assert_eq!(results[0], results[1], "{id:?}");
    }
}

#[test]
fn ordinary_words_find_commands_and_a_changed_query_starts_at_its_best_match() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-words");
    for (words, id) in [
        ("reload", CommandId::Refresh),
        ("parent", CommandId::Up),
        ("thumbnails", CommandId::ViewGrid),
        ("large icons", CommandId::GridLarge),
        ("newest", CommandId::SortByModified),
        ("Hide Sidebar", CommandId::ToggleSidebar),
        ("dotf", CommandId::ToggleHidden),
        ("address", CommandId::GoToFolder),
        // A label that holds the word beats a synonym: "parent folder" is Up.
        ("folder", CommandId::GoToFolder),
        ("close", CommandId::CloseTab),
    ] {
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, words);
        assert_eq!(app.commands.selected_id(), Some(id as u32), "{words}");
        host.event(&mut app, esc());
    }

    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "s");
    for _ in 0..4 {
        host.event(&mut app, key(KeyName::Down, Mods::default()));
    }
    let moved = app.commands.selected_id();
    paint_all(&mut app, &mut host);
    assert_eq!(app.commands.selected_id(), moved);
    type_str(&mut app, &mut host, "o");
    assert_eq!(
        app.commands.selected_id(),
        Some(CommandId::SortByName as u32)
    );
    assert_eq!(app.commands.listed_ids()[0], CommandId::SortByName as u32);
    assert_eq!(app.commands.scroll(), 0.);

    // Nothing matches: Enter has nothing to run and the box keeps working.
    type_str(&mut app, &mut host, "zzz");
    assert!(app.commands.listed_ids().is_empty());
    paint_all(&mut app, &mut host);
    host.event(&mut app, enter());
    assert!(app.commands.is_open());
    for _ in 0.."sozzz".len() {
        host.event(&mut app, key(KeyName::Backspace, Mods::default()));
    }
    assert_eq!(app.commands.query(), "");
    assert!(listed(&app, CommandId::NewTab));
    no_launch(app, calls);
}

#[test]
fn the_empty_list_puts_recent_first_and_what_cannot_run_last_in_its_group() {
    use CommandId::*;
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-browse");
    let at = |app: &MdfileApp, id: CommandId| {
        app.commands
            .listed_ids()
            .iter()
            .position(|&i| i == id as u32)
            .unwrap()
    };
    host.event(&mut app, f1());
    // One tab, no history, nothing selected.
    assert_eq!(at(&app, Up), 0);
    assert!(at(&app, GoToFolder) < at(&app, Back));
    assert!(at(&app, Back) < at(&app, NewTab));
    assert!(at(&app, NewTab) < at(&app, NextTab));
    assert!(at(&app, SelectAll) < at(&app, SelectNone));
    assert!(at(&app, OpenInNewTab) > at(&app, SelectNone));
    host.event(&mut app, esc());

    run(&mut app, &mut host, SelectAll);
    host.event(&mut app, f1());
    assert_eq!(at(&app, SelectAll), 0);
    assert!(at(&app, SelectNone) > at(&app, ToggleSidebar));
    host.event(&mut app, esc());

    // A recent command that cannot run now goes back to its group.
    run(&mut app, &mut host, NewTab);
    host.event(&mut app, f1());
    assert_eq!(at(&app, NewTab), 0);
    assert!(at(&app, SelectAll) > at(&app, ToggleSidebar));
    host.event(&mut app, esc());
    for id in [
        ViewGrid,
        GridHuge,
        SortByName,
        ToggleHidden,
        SelectAll,
        ResetWidths,
    ] {
        assert!(!can_run(&mut app, &mut host, id), "{id:?} on Home");
    }
    assert!(can_run(&mut app, &mut host, GoToFolder));
    app.navigate(&mut host, folder(base));
    settle(&mut app, &mut host);
    assert!(can_run(&mut app, &mut host, ViewGrid));
    no_launch(app, calls);
}

#[test]
fn grid_sizes_switch_the_view_and_stay_with_their_tab() {
    use CommandId::*;
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-grid-size");
    run(&mut app, &mut host, GridHuge);
    assert_eq!(
        (app.details.view(), app.details.grid_size()),
        (View::Grid, Size::Huge)
    );
    assert!(matches!(
        &app.window().active_tab().active_pane().unwrap().descriptor,
        TabDescriptor::Folder(t) if t.view == View::Grid
    ));
    paint_all(&mut app, &mut host);
    assert!(!can_run(&mut app, &mut host, GridHuge));
    assert!(!can_run(&mut app, &mut host, ViewGrid));

    run(&mut app, &mut host, DuplicateTab);
    settle(&mut app, &mut host);
    run(&mut app, &mut host, GridSmall);
    assert_eq!(app.details.grid_size(), Size::Small);
    // The new geometry takes no click before it is painted.
    host.event(&mut app, press(300., 155., Button::Left));
    host.event(&mut app, release(300., 155., Button::Left));
    assert!(app.details.selection().is_empty());
    paint_all(&mut app, &mut host);
    host.event(&mut app, press(280., 130., Button::Left));
    host.event(&mut app, release(280., 130., Button::Left));
    assert_eq!(app.details.selection().single(), Some(0));

    run(&mut app, &mut host, PreviousTab);
    settle(&mut app, &mut host);
    assert_eq!(app.details.grid_size(), Size::Huge);
    // Details keeps the size for the way back.
    run(&mut app, &mut host, ViewDetails);
    paint_all(&mut app, &mut host);
    assert!(can_run(&mut app, &mut host, GridHuge));
    run(&mut app, &mut host, ViewGrid);
    assert_eq!(app.details.grid_size(), Size::Huge);
    no_launch(app, calls);
}

#[test]
fn selection_commands_work_in_both_views_and_never_open_a_file() {
    use CommandId::*;
    for view in [ViewDetails, ViewGrid] {
        let (_fixture, mut app, mut host, _base, calls) =
            ready_folder(&format!("palette-select-{view:?}"));
        host.event(&mut app, chord(view));
        paint_all(&mut app, &mut host);
        let all = app.pane.as_ref().unwrap().row_count();
        assert!(!can_run(&mut app, &mut host, SelectNone));
        run(&mut app, &mut host, InvertSelection);
        assert_eq!(app.details.selection().len(), all);
        run(&mut app, &mut host, InvertSelection);
        assert!(app.details.selection().is_empty());

        // A run from the top, then the rest of the rows. The cursor does not follow.
        paint_all(&mut app, &mut host);
        host.event(&mut app, key(KeyName::Home, Mods::default()));
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        for _ in 0..2 {
            host.event(&mut app, key(KeyName::Right, shift));
            host.event(&mut app, key(KeyName::Down, shift));
        }
        let cursor = app.details.selection().cursor();
        let kept = app.details.selection().len();
        assert!((1..all).contains(&kept));
        run(&mut app, &mut host, InvertSelection);
        assert_eq!(app.details.selection().len(), all - kept);
        assert_eq!(app.details.selection().cursor(), cursor);
        paint_all(&mut app, &mut host);
        host.event(&mut app, enter());
        assert!(!app.tabs.file_pending);

        host.event(&mut app, chord(SelectAll));
        assert_eq!(app.details.selection().len(), all);
        run(&mut app, &mut host, SelectNone);
        assert!(app.details.selection().is_empty());
        no_launch(app, calls);
    }
}

#[test]
fn open_in_new_tab_needs_one_folder_and_stays_in_the_background() {
    use CommandId::*;
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-new-tab");
    assert!(!can_run(&mut app, &mut host, OpenInNewTab));
    for view in [ViewDetails, ViewGrid] {
        if app.details.view() != View::Grid && view == ViewGrid {
            run(&mut app, &mut host, view);
        }
        paint_all(&mut app, &mut host);
        // Folders come first, files last.
        host.event(&mut app, key(KeyName::End, Mods::default()));
        paint_all(&mut app, &mut host);
        assert!(!can_run(&mut app, &mut host, OpenInNewTab), "a file");
        host.event(&mut app, key(KeyName::Home, Mods::default()));
        paint_all(&mut app, &mut host);
        let count = app.window().tabs().len();
        run(&mut app, &mut host, OpenInNewTab);
        assert_eq!(app.window().tabs().len(), count + 1);
        assert_eq!(app.window().active_index(), 0);
        let opened = &app.window().tabs()[1].active_pane().unwrap().descriptor;
        assert!(
            matches!(opened, TabDescriptor::Folder(t) if t.folder == base.join_segment("child"))
        );
        assert_eq!(app.address.base().as_folder(), Some(&base));
    }
    no_launch(app, calls);
}

#[test]
fn an_empty_folder_still_offers_hidden_items_but_no_row_commands() {
    use CommandId::*;
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-empty");
    go(&mut app, &mut host, base.join_segment("sub"));
    assert_eq!(app.pane.as_ref().unwrap().row_count(), 0);
    for id in [
        ViewGrid,
        GridSmall,
        SelectAll,
        InvertSelection,
        OpenInNewTab,
    ] {
        assert!(!can_run(&mut app, &mut host, id), "{id:?}");
    }
    assert!(can_run(&mut app, &mut host, SortBySize));
    run(&mut app, &mut host, ToggleHidden);
    assert!(app.pane.as_ref().unwrap().show_hidden());
    no_launch(app, calls);
}

#[test]
fn the_open_card_follows_a_finished_load_and_the_paint_of_its_rows() {
    use CommandId::*;
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-follow");
    app.begin_navigation(folder(base), None, Instant::now());
    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "grid view");
    assert_eq!(app.commands.selected_id(), None);
    paint_all(&mut app, &mut host);
    host.drain_until(&mut app, |app| {
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    assert_eq!(app.commands.selected_id(), Some(ViewGrid as u32));
    // The row became live after the last paint, so a click has to wait for the next one.
    let row = app.commands.row_rect(0);
    click_at(&mut app, &mut host, row.cx(), row.cy());
    assert!(app.commands.is_open());
    paint_all(&mut app, &mut host);
    click_at(&mut app, &mut host, row.cx(), row.cy());
    assert_eq!(app.details.view(), View::Grid);

    paint_all(&mut app, &mut host);
    host.event(&mut app, key(KeyName::Home, Mods::default()));
    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "open in new tab");
    assert_eq!(app.commands.selected_id(), None);
    paint_all(&mut app, &mut host);
    assert_eq!(app.commands.selected_id(), Some(OpenInNewTab as u32));
    no_launch(app, calls);
}

#[test]
fn enter_never_runs_the_row_the_highlight_was_pushed_to() {
    use CommandId::*;
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-displaced");
    assert!(point_at(&mut app, &mut host, ViewGrid as u32));
    paint_all(&mut app, &mut host);
    // The folder reloads under the card.
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    app.schedule_details(&mut host);
    let landed = app.commands.selected_id();
    assert!(landed.is_some() && landed != Some(ViewGrid as u32));
    host.event(&mut app, enter());
    assert!(app.commands.is_open());
    assert_eq!(app.address.base().as_folder(), Some(&base));

    // Its row takes the highlight back when it can run again.
    host.event(&mut app, esc());
    settle(&mut app, &mut host);
    assert!(point_at(&mut app, &mut host, ViewGrid as u32));
    app.begin_navigation(folder(base), None, Instant::now());
    app.schedule_details(&mut host);
    assert_ne!(app.commands.selected_id(), Some(ViewGrid as u32));
    settle(&mut app, &mut host);
    assert_eq!(app.commands.selected_id(), Some(ViewGrid as u32));
    host.event(&mut app, enter());
    assert_eq!(app.details.view(), View::Grid);

    // Moving from the new place is a choice of its own.
    assert!(point_at(&mut app, &mut host, SelectAll as u32));
    let id = app.window().active_tab().id();
    let folder = app.address.base().as_folder().unwrap().clone();
    app.begin_navigation(super::folder(folder), None, Instant::now());
    app.schedule_details(&mut host);
    assert!(point_at(&mut app, &mut host, NewTab as u32));
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 2);
    assert_ne!(app.window().active_tab().id(), id);
    no_launch(app, calls);
}

#[test]
fn control_h_keeps_focus_and_leaves_text_and_composition_alone() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-ctrl-h");
    let hidden = |app: &MdfileApp| app.pane.as_ref().unwrap().show_hidden();
    let toggle = chord(CommandId::ToggleHidden);
    host.edit_address(&mut app);
    host.event(&mut app, toggle.clone());
    assert!(!hidden(&app) && app.address.active());
    host.event(&mut app, esc());

    host.event(&mut app, preedit());
    host.event(&mut app, toggle.clone());
    assert!(!hidden(&app) && app.details.composing());
    host.event(&mut app, Event::ImeDisabled);

    let mut repeat = toggle.clone();
    if let Event::Key(k) = &mut repeat {
        k.repeat = true;
    }
    host.event(&mut app, repeat);
    assert!(!hidden(&app));
    host.event(&mut app, key(KeyName::F(6), Mods::default()));
    let region = app.region();
    assert_ne!(region, Region::Rows);
    if region == Region::Address {
        host.event(&mut app, key(KeyName::F(6), Mods::default()));
    }
    assert_eq!(app.region(), Region::Sidebar);
    host.event(&mut app, toggle);
    assert!(hidden(&app));
    assert_eq!(app.region(), Region::Sidebar);
    no_launch(app, calls);
}

#[test]
fn opening_the_card_ends_a_held_view_button() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-view-press");
    let grid = app.skin.status_view(app.skin.status_views(host.size), 1);
    host.event(&mut app, press(grid.cx(), grid.cy(), Button::Left));
    assert!(app.pressed.held().is_some());
    host.event(&mut app, f1());
    assert!(app.commands.is_open());
    assert!(app.pressed.held().is_none() && app.hover.is_none());
    host.event(&mut app, release(grid.cx(), grid.cy(), Button::Left));
    assert!(app.commands.is_open());
    assert_eq!(app.details.view(), View::Details);

    // The painted button under the card is out of reach; a press there only closes the card.
    paint_all(&mut app, &mut host);
    click_at(&mut app, &mut host, grid.cx(), grid.cy());
    assert!(!app.commands.is_open());
    assert_eq!(app.details.view(), View::Details);
    click_at(&mut app, &mut host, grid.cx(), grid.cy());
    assert_eq!(app.details.view(), View::Grid);
    no_launch(app, calls);
}

#[test]
fn places_open_like_the_sidebar_and_a_changed_drive_cannot_run() {
    const VIDEOS: &str = "go to videos";
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-places");
    let sub = base.join_segment("sub");
    app.places.fixture_pin(sub.clone());
    app.sidebar.set_drives(&crate::sidebar::tests::fixtures());
    app.places.fixture_drive = Some(('E', base.join_segment("child")));

    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "pinned");
    assert_eq!(app.commands.listed_ids().len(), 7);
    host.event(&mut app, esc());
    host.event(&mut app, f1());
    type_str(&mut app, &mut host, VIDEOS);
    host.event(&mut app, enter());
    settle(&mut app, &mut host);
    assert_eq!(app.address.base().as_folder(), Some(&sub));

    // From Home, into the same tab, and the choice is recent afterwards.
    run(&mut app, &mut host, CommandId::NewTab);
    paint_all(&mut app, &mut host);
    host.event(&mut app, f1());
    type_str(&mut app, &mut host, "kingston (e");
    let drive = app.commands.selected_id();
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 2);
    settle(&mut app, &mut host);
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("child"))
    );
    host.event(&mut app, f1());
    assert_eq!(Some(app.commands.listed_ids()[0]), drive);

    // The drive goes while its row is selected: Enter must not reach whatever is there now.
    type_str(&mut app, &mut host, "kingston (e");
    assert_eq!(app.commands.selected_id(), drive);
    let generation = app.pane.as_ref().unwrap().generation();
    app.places.fixture_update = DriveUpdate::disconnected('E');
    host.event(&mut app, enter());
    assert!(app.commands.is_open());
    assert_ne!(app.commands.selected_id(), drive);
    assert_eq!(app.pane.as_ref().unwrap().generation(), generation);
    no_launch(app, calls);
}

/// Mockup 12's card: 640 wide at (320, 96), a 50 px box, 34 px rows. The rows differ from the
/// mockup, which lists the finished product's commands.
#[test]
fn look_a_12() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-look");
    app.sidebar.set_drives(&crate::sidebar::tests::fixtures());
    for (name, query) in [("palette", ""), ("palette-query", "co")] {
        host.event(&mut app, f1());
        type_str(&mut app, &mut host, query);
        for (theme, pal) in [("light", LIGHT), ("dark", mdshared_ui::theme::DARK)] {
            app.pal = pal;
            for percent in [100, 125, 150] {
                let scale = percent as f32 / 100.;
                let width = 1280 * percent / 100;
                let mut image = mdshared_text::Bitmap::new(width, 800 * percent / 100);
                let mut p = Painter::new(&mut image, &mut host.gfx, scale);
                p.fill(Rect::new(0., 0., 1280., 800.), pal.page);
                app.draw_title(&mut p, 1280., "Files", true);
                p.fill(app.skin.bar_rect(1280.), pal.bar);
                app.draw_command_button(&mut p, 1280.);
                app.draw_content(&mut p, host.size, true, Instant::now());
                if let Some(dir) = std::env::var_os("MDFILE_PALETTE_RENDERS") {
                    let file = format!("{name}-{theme}-{percent}.png");
                    image.write_png(&PathBuf::from(dir).join(file)).unwrap();
                }
                let card = app.commands.card_rect();
                assert_eq!((card.x, card.y, card.w), (320., 96., 640.));
                assert_eq!(app.commands.field_rect(), Rect::new(320., 96., 640., 50.));
                assert_eq!(app.commands.list_rect().y, 147.);
                let selected = app.commands.selected_id();
                let row = app
                    .commands
                    .listed_ids()
                    .iter()
                    .position(|&id| Some(id) == selected)
                    .map(|i| app.commands.row_rect(i))
                    .unwrap();
                assert_eq!((row.x, row.w, row.h), (326., 628., 34.));
                let pixel = |x: f32, y: f32| {
                    let at = |v: f32| (v * scale).round() as usize;
                    let i = (at(y) * width as usize + at(x)) * 4;
                    [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
                };
                assert_eq!(pixel(row.right() - 4., row.cy()), pal.on);
                assert_eq!(pixel(324., 120.), pal.popup);
                assert_ne!(pixel(500., 146.), pal.popup);
            }
        }
        host.event(&mut app, esc());
    }
    no_launch(app, calls);
}
