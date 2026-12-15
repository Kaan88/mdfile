use super::*;
use crate::app::palette_ui::CommandId;

fn paint_all(app: &mut MdfileApp, host: &mut Host) -> Option<Rect> {
    let mut image = mdshared_text::Bitmap::new(host.size.0 as _, host.size.1 as _);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_title(&mut p, host.size.0, "Files", host.focused);
    app.draw_command_button(&mut p, host.size.0);
    let (ime, _) = app.draw_content(&mut p, host.size, host.focused, Instant::now());
    #[cfg(feature = "a11y")]
    {
        app.layout_title_nodes(host.size.0);
        app.layout_command_palette(host.size);
        host.tree = Host::frame(app);
    }
    ime
}

fn ctrl_shift_p() -> Event {
    key(
        KeyName::Char('p'),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    )
}

fn ctrl_p() -> Event {
    key(
        KeyName::Char('p'),
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    )
}

fn f1() -> Event {
    key(KeyName::F(1), Mods::default())
}

fn esc() -> Event {
    key(KeyName::Escape, Mods::default())
}

fn type_str(app: &mut MdfileApp, host: &mut Host, s: &str) {
    for ch in s.chars() {
        let name = if ch == ' ' {
            KeyName::Space
        } else {
            KeyName::Char(ch)
        };
        host.event(
            app,
            Event::Key(mdshared_ui::host::KeyPress {
                name: Some(name),
                mods: Mods::default(),
                text: Some(ch.to_string()),
                repeat: false,
            }),
        );
    }
}

fn press(x: f32, y: f32, button: Button) -> Event {
    Event::Press {
        x,
        y,
        button,
        clicks: 1,
    }
}

fn release(x: f32, y: f32, button: Button) -> Event {
    Event::Release { x, y, button }
}

fn click_at(app: &mut MdfileApp, host: &mut Host, x: f32, y: f32) {
    host.event(app, press(x, y, Button::Left));
    host.event(app, release(x, y, Button::Left));
}

fn ready_folder(
    tag: &str,
) -> (
    Fixture,
    MdfileApp,
    Host,
    FolderPath,
    mpsc::Receiver<std::path::PathBuf>,
) {
    let (fixture, mut app, rx, base, _) = isolated(tag);
    let calls = fake(&mut app);
    fs::create_dir(fixture.0.join("sub")).unwrap();
    fs::write(fixture.0.join("alpha.txt"), b"hello").unwrap();
    fs::write(fixture.0.join("beta.txt"), b"world!").unwrap();
    fs::write(fixture.0.join(".hidden"), b"secret").unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint_all(&mut app, &mut host);
    (fixture, app, host, base, calls)
}

#[test]
fn shortcuts_mouse_opener_and_no_ctrl_p() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-openers");

    // Ctrl+P indexed mode is intentionally not wired.
    host.event(&mut app, ctrl_p());
    assert!(!app.commands.is_open());

    // Repeated Ctrl+Shift+P and F1 are ignored.
    host.event(
        &mut app,
        Event::Key(mdshared_ui::host::KeyPress {
            name: Some(KeyName::F(1)),
            mods: Mods::default(),
            text: None,
            repeat: true,
        }),
    );
    assert!(!app.commands.is_open());

    // Ctrl+Shift+P opens, Esc closes.
    host.event(&mut app, ctrl_shift_p());
    assert!(app.commands.is_open());
    host.event(&mut app, esc());
    assert!(!app.commands.is_open());

    // F1 opens, Esc closes.
    host.event(&mut app, f1());
    assert!(app.commands.is_open());
    host.event(&mut app, esc());
    assert!(!app.commands.is_open());

    // Mouse opener button: drag off cancels without opening and consumes release.
    let btn = app.command_button_rect(host.size.0).unwrap();
    host.event(&mut app, press(btn.cx(), btn.cy(), Button::Left));
    assert!(app.commands.busy());
    host.event(&mut app, Event::PointerMove { x: 530., y: 130. });
    host.event(&mut app, release(530., 130., Button::Left));
    assert!(!app.commands.is_open());
    assert!(!app.commands.busy());
    assert!(app.details.selection().is_empty());

    // Click inside painted command button opens the palette.
    click_at(&mut app, &mut host, btn.cx(), btn.cy());
    assert!(app.commands.is_open());
    host.event(&mut app, esc());
    assert!(!app.commands.is_open());

    // Resize invalidates painted button geometry; clicking before repaint does not open.
    host.size = (1200., 800.);
    host.event(&mut app, Event::Resize { w: 1200., h: 800. });
    let resized_btn = app.command_button_rect(host.size.0).unwrap();
    click_at(&mut app, &mut host, resized_btn.cx(), resized_btn.cy());
    assert!(!app.commands.is_open());

    // After repaint at new width, mouse opener works again.
    paint_all(&mut app, &mut host);
    click_at(&mut app, &mut host, resized_btn.cx(), resized_btn.cy());
    assert!(app.commands.is_open());
    host.event(&mut app, esc());

    no_launch(app, calls);
}

#[test]
fn stable_command_ids_recent_reordering_and_safe_commands() {
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-commands");

    host.event(&mut app, ctrl_shift_p());
    paint_all(&mut app, &mut host);
    let initial = app.commands.listed_ids();
    assert!(initial.contains(&(CommandId::GoToFolder as u32)));
    assert!(initial.contains(&(CommandId::ViewGrid as u32)));
    assert!(initial.contains(&(CommandId::NewTab as u32)));
    assert!(initial.contains(&(CommandId::ToggleSidebar as u32)));
    // Type sorting is disabled in Details and must not be offered.
    assert!(!initial.contains(&26));

    // Filtering to a disabled command keeps it listed, does not execute on Enter.
    type_str(&mut app, &mut host, "forward");
    assert_eq!(app.commands.listed_ids(), vec![CommandId::Forward as u32]);
    assert_eq!(app.commands.selected_id(), None);
    host.event(&mut app, enter());
    assert!(app.commands.is_open());

    // Close and reopen, switch to Grid view via command palette.
    host.event(&mut app, esc());
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "grid view");
    assert_eq!(app.commands.selected_id(), Some(CommandId::ViewGrid as u32));
    host.event(&mut app, enter());
    assert!(!app.commands.is_open());
    assert_eq!(app.details.view(), View::Grid);

    // Reopen: ViewGrid is now disabled; run NewTab and confirm Recent promotion
    // keeps its permanent CommandId.
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "new tab");
    assert_eq!(app.commands.selected_id(), Some(CommandId::NewTab as u32));
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 2);

    host.event(&mut app, f1());
    let reordered = app.commands.listed_ids();
    assert_eq!(reordered[0], CommandId::NewTab as u32);
    assert_eq!(
        reordered
            .iter()
            .filter(|&&id| id == CommandId::NewTab as u32)
            .count(),
        1
    );

    // Close tab then reopen closed tab through the palette.
    type_str(&mut app, &mut host, "close tab");
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 1);
    assert!(app.window().can_reopen());

    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "reopen closed");
    assert_eq!(
        app.commands.selected_id(),
        Some(CommandId::ReopenClosedTab as u32)
    );
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 2);

    // Switch back to first tab (the folder) and toggle sidebar + hidden + sort.
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "previous tab");
    host.event(&mut app, enter());
    host.drain_until(&mut app, |app| {
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    assert_eq!(app.address.base().as_folder(), Some(&base));
    paint_all(&mut app, &mut host);

    let sidebar_before = app
        .sidebar
        .layout(Rect::new(0., 0., host.size.0, host.size.1))
        .w;
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "toggle sidebar");
    host.event(&mut app, enter());
    let sidebar_after = app
        .sidebar
        .layout(Rect::new(0., 0., host.size.0, host.size.1))
        .w;
    assert_ne!(sidebar_before, sidebar_after);

    let hidden_before = app.pane.as_ref().unwrap().show_hidden();
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "show hidden");
    assert_eq!(
        app.commands.selected_id(),
        Some(CommandId::ToggleHidden as u32),
        "phase={:?} blocks={} listed={:?}",
        app.pane.as_ref().map(|p| p.phase()),
        app.details.blocks_listing(),
        app.commands.listed_ids()
    );
    host.event(&mut app, enter());
    assert_ne!(app.pane.as_ref().unwrap().show_hidden(), hidden_before);

    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "sort by size");
    host.event(&mut app, enter());
    host.drain_until(&mut app, |app| !app.pane.as_ref().unwrap().view_pending());
    assert_eq!(
        app.pane
            .as_ref()
            .unwrap()
            .displayed_view()
            .unwrap()
            .sort
            .column,
        mdfile_core::listing::Column::Size
    );

    no_launch(app, calls);
}

#[test]
fn go_to_folder_reuses_existing_address_editor_and_preserves_draft_on_escape() {
    let (fixture, mut app, mut host, base, calls) = ready_folder("palette-goto");

    assert!(!app.address.active());
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "go to folder");
    assert_eq!(
        app.commands.selected_id(),
        Some(CommandId::GoToFolder as u32)
    );
    host.event(&mut app, enter());

    // Existing AddressBar editor now owns focus.
    assert!(!app.commands.is_open());
    assert!(app.address.active());
    assert_eq!(app.region(), Region::Address);

    // Type a draft, open palette, cancel with Esc: draft stays editable.
    let sub_path = fixture.0.join("sub");
    let sub_str = sub_path.to_string_lossy().into_owned();
    type_str(&mut app, &mut host, &sub_str);
    host.event(&mut app, f1());
    assert!(app.commands.is_open());
    let ime_open = paint_all(&mut app, &mut host);
    assert_eq!(ime_open, Some(app.commands.field_rect()));

    host.event(&mut app, esc());
    assert!(!app.commands.is_open());
    assert!(app.address.active());
    assert_eq!(app.region(), Region::Address);

    // Submitting the preserved draft navigates through the normal AddressBar path.
    host.event(&mut app, enter());
    let end = Instant::now() + Duration::from_secs(5);
    while app.address.base().as_folder() != Some(&base.join_segment("sub"))
        || !matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    {
        assert!(Instant::now() < end, "timed out navigating via AddressBar");
        app.route_message(&mut host, Msg::Address);
        app.route_message(&mut host, Msg::Listing);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("sub"))
    );

    no_launch(app, calls);
}

#[test]
fn modal_ownership_with_title_address_history_and_details() {
    let (_fixture, mut app, mut host, base, calls) = ready_folder("palette-modal");

    // Navigate to child so Back history is available.
    app.navigate(&mut host, folder(base.join_segment("sub")));
    host.drain_until(&mut app, |app| {
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    paint_all(&mut app, &mut host);

    // 1) Title modal blocks palette shortcuts and mouse opener.
    host.event(&mut app, press(100., 23., Button::Right));
    host.event(&mut app, release(100., 23., Button::Right));
    assert!(app.title.modal());
    host.event(&mut app, ctrl_shift_p());
    assert!(!app.commands.is_open());
    host.event(&mut app, f1());
    assert!(!app.commands.is_open());
    let btn = app.command_button_rect(host.size.0).unwrap();
    click_at(&mut app, &mut host, btn.cx(), btn.cy());
    assert!(!app.commands.is_open());
    assert!(!app.title.modal());

    // 2) History menu blocks palette shortcuts and mouse opener.
    app.open_history(&mut host);
    assert!(app.history_menu.is_some());
    host.event(&mut app, ctrl_shift_p());
    assert!(!app.commands.is_open());
    host.event(&mut app, f1());
    assert!(!app.commands.is_open());
    click_at(&mut app, &mut host, btn.cx(), btn.cy());
    assert!(!app.commands.is_open());
    assert!(app.history_menu.is_none());

    // 2b) Address modal popup (edit context menu) blocks palette shortcuts and opener.
    host.event(
        &mut app,
        key(
            KeyName::Char('l'),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        ),
    );
    assert!(app.address.active());
    paint_all(&mut app, &mut host);
    let addr = app.skin.address_rect(host.size.0);
    host.event(&mut app, press(addr.cx(), addr.cy(), Button::Right));
    host.event(&mut app, release(addr.cx(), addr.cy(), Button::Right));
    assert!(app.address.modal_popup());
    host.event(&mut app, ctrl_shift_p());
    assert!(!app.commands.is_open());
    host.event(&mut app, f1());
    assert!(!app.commands.is_open());
    click_at(&mut app, &mut host, btn.cx(), btn.cy());
    assert!(!app.commands.is_open());
    assert!(!app.address.modal_popup());
    host.event(&mut app, esc());

    // 3) Palette open owns keyboard and pointer over title/tabs/details.
    let tab_count = app.window().tabs().len();
    host.event(&mut app, ctrl_shift_p());
    paint_all(&mut app, &mut host);
    assert!(app.commands.is_open());

    // Ctrl+T must not open a tab behind the palette.
    host.event(
        &mut app,
        key(
            KeyName::Char('t'),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        ),
    );
    assert_eq!(app.window().tabs().len(), tab_count);
    assert!(app.commands.is_open());

    // Right-click on the title strip outside the card dismisses the palette
    // without opening a title context menu.
    host.event(&mut app, press(100., 23., Button::Right));
    assert!(!app.commands.is_open());
    assert!(!app.title.modal());
    host.event(&mut app, release(100., 23., Button::Right));
    assert!(!app.title.modal());

    // Clicking an enabled palette row executes it via mouse Press + Release.
    let tabs_before = app.window().tabs().len();
    host.event(&mut app, ctrl_shift_p());
    type_str(&mut app, &mut host, "new tab");
    paint_all(&mut app, &mut host);
    assert_eq!(app.commands.selected_id(), Some(CommandId::NewTab as u32));
    let row0 = app.commands.row_rect(0);
    click_at(&mut app, &mut host, row0.cx(), row0.cy());
    assert!(!app.commands.is_open());
    assert_eq!(app.window().tabs().len(), tabs_before + 1);

    // Focus loss closes the palette cleanly.
    host.event(&mut app, ctrl_shift_p());
    assert!(app.commands.is_open());
    host.event(&mut app, Event::Focus(false));
    assert!(!app.commands.is_open());
    host.event(&mut app, Event::Focus(true));

    no_launch(app, calls);
}

#[test]
fn ime_before_preedit_and_cancelled_composition_discard() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-ime");

    // 1) Open palette and test IME before preedit + during preedit.
    host.event(&mut app, ctrl_shift_p());
    paint_all(&mut app, &mut host);

    if cfg!(windows) {
        host.event(&mut app, Event::ImeEnabled);
        // Enter before first Preedit must NOT execute the selected command.
        host.event(&mut app, enter());
        assert!(app.commands.is_open());
        assert_eq!(app.details.view(), View::Details);
        host.event(&mut app, key(KeyName::Tab, Mods::default()));
        assert!(app.commands.is_open());
    }

    host.event(
        &mut app,
        Event::Preedit(Some(Preedit {
            text: "gri".into(),
            cursor: Some((0, 3)),
        })),
    );
    host.event(&mut app, enter());
    assert!(app.commands.is_open());
    host.event(&mut app, key(KeyName::Tab, Mods::default()));
    assert!(app.commands.is_open());

    // Commit IME text filters the palette; subsequent Enter runs it.
    host.event(&mut app, Event::Text("grid view".into()));
    assert_eq!(app.commands.query(), "grid view");
    assert_eq!(app.commands.selected_id(), Some(CommandId::ViewGrid as u32));
    host.event(&mut app, enter());
    assert!(!app.commands.is_open());
    assert_eq!(app.details.view(), View::Grid);

    // 2) Closing while composing discards late Preedit/Text so nothing leaks.
    host.event(&mut app, ctrl_shift_p());
    host.event(
        &mut app,
        Event::Preedit(Some(Preedit {
            text: "a".into(),
            cursor: Some((0, 1)),
        })),
    );
    host.event(&mut app, esc());
    assert!(!app.commands.is_open());
    host.event(&mut app, Event::Text("alpha".into()));
    assert!(app.details.selection().is_empty());

    // 3) Opening palette while AddressBar is composing discards late AddressBar text.
    host.event(
        &mut app,
        key(
            KeyName::Char('l'),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        ),
    );
    assert!(app.address.active());
    host.event(
        &mut app,
        Event::Preedit(Some(Preedit {
            text: "draft".into(),
            cursor: Some((0, 5)),
        })),
    );
    host.event(&mut app, ctrl_shift_p());
    assert!(app.commands.is_open());
    host.event(&mut app, Event::Text("stale".into()));
    assert_eq!(app.commands.query(), "");

    host.event(&mut app, esc());
    no_launch(app, calls);
}

#[test]
fn stale_press_release_unpainted_and_press_lost() {
    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-stale-pointer");

    // 1) Unpainted barrier: press+release on row 0 before paint must not execute.
    host.event(&mut app, ctrl_shift_p());
    assert!(app.commands.is_open());
    assert!(!app.commands.is_painted());
    let row0 = app.commands.row_rect(0);
    click_at(&mut app, &mut host, row0.cx(), row0.cy());
    assert!(app.commands.is_open());

    // 2) Stale release from a press begun before opening cannot activate a row.
    paint_all(&mut app, &mut host);
    assert!(app.commands.is_painted());
    host.event(&mut app, esc());
    host.event(&mut app, ctrl_shift_p());
    paint_all(&mut app, &mut host);
    let row0 = app.commands.row_rect(0);
    // Release with no matching Press while open is swallowed.
    host.event(&mut app, release(row0.cx(), row0.cy(), Button::Left));
    assert!(app.commands.is_open());

    // 3) Press on palette row followed by PressLost cancels activation.
    host.event(&mut app, press(row0.cx(), row0.cy(), Button::Left));
    host.event(
        &mut app,
        Event::PressLost {
            button: Button::Left,
        },
    );
    host.event(&mut app, release(row0.cx(), row0.cy(), Button::Left));
    assert!(app.commands.is_open());

    // 4) Press outside card dismisses palette; matching Release over Details row
    // is swallowed and does not select or open any file.
    let outside_x = app.commands.card_rect().right() + 20.0;
    host.event(&mut app, press(outside_x, 130., Button::Left));
    assert!(!app.commands.is_open());
    host.event(&mut app, release(530., 130., Button::Left));
    assert!(app.details.selection().is_empty());

    // 5) Press on palette row, then Escape closes palette; trailing Release is swallowed.
    host.event(&mut app, ctrl_shift_p());
    paint_all(&mut app, &mut host);
    let row0 = app.commands.row_rect(0);
    host.event(&mut app, press(row0.cx(), row0.cy(), Button::Left));
    host.event(&mut app, esc());
    assert!(!app.commands.is_open());
    host.event(&mut app, release(530., 130., Button::Left));
    assert!(app.details.selection().is_empty());

    // 6) Pressing F1 while holding the command button cancels the button press
    // without leaking F1 to Details (must remain in Grid view).
    app.details.set_view(View::Grid);
    paint_all(&mut app, &mut host);
    let btn = app.command_button_rect(host.size.0).unwrap();
    host.event(&mut app, press(btn.cx(), btn.cy(), Button::Left));
    host.event(&mut app, f1());
    assert!(!app.commands.is_open());
    assert_eq!(app.details.view(), View::Grid);
    host.event(&mut app, release(btn.cx(), btn.cy(), Button::Left));
    assert!(!app.commands.is_open());

    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn accessibility_tree_actions_and_stale_rejection() {
    use accesskit::{Action, ActionData, ActionRequest, NodeId, TreeId};

    let req = |target_node: NodeId, action: Action, data: Option<ActionData>| {
        Event::Action(ActionRequest {
            target_node,
            action,
            target_tree: TreeId::ROOT,
            data,
        })
    };

    let (_fixture, mut app, mut host, _base, calls) = ready_folder("palette-a11y");

    // 1) CommandPaletteButton opens the palette through AccessKit Click.
    let btn_id = a11y::id("CommandPaletteButton");
    assert!(host.tree.accepts(btn_id));
    let details_row = {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let focus = app.build_nodes(&mut tree, "Files", 1.);
        tree.end(focus)
            .nodes
            .into_iter()
            .find(|(_, node)| node.label() == Some("alpha.txt"))
            .unwrap()
            .0
    };
    host.event(&mut app, req(btn_id, Action::Click, None));
    assert!(app.commands.is_open());

    // 2) Stale tree action targeting Details row while palette is open is rejected.
    assert!(host.tree.accepts(details_row));
    host.event(&mut app, req(details_row, Action::Click, None));
    assert!(app.commands.is_open());
    assert!(app.details.selection().is_empty());

    // Rebuild tree with palette open: previous nodes are now hidden behind palette.
    paint_all(&mut app, &mut host);
    assert!(!host.tree.accepts(details_row));
    assert!(!host.tree.accepts(btn_id));

    let author1 = app.commands.current_author();
    let dialog1 = a11y::id(&author1);
    let query1 = a11y::id(&format!("{author1}Query"));
    let results1 = a11y::id(&format!("{author1}Results"));
    let forward1 = a11y::item_id(results1, CommandId::Forward as usize);
    let grid1 = a11y::item_id(results1, CommandId::ViewGrid as usize);
    let new_tab1 = a11y::item_id(results1, CommandId::NewTab as usize);
    assert!(host.tree.accepts(dialog1));
    assert!(host.tree.accepts(query1));
    assert!(host.tree.accepts(grid1));

    // 3) Disabled entry Click is rejected.
    host.event(&mut app, req(forward1, Action::Click, None));
    assert!(app.commands.is_open());

    // 4) Close and reopen (serial increments); stale serial-1 row Click is rejected
    // even if host.tree still serves serial-1!
    let old_tree = Host::frame(&app);
    host.event(&mut app, req(dialog1, Action::Collapse, None));
    assert!(!app.commands.is_open());
    host.event(&mut app, ctrl_shift_p());
    assert!(app.commands.is_open());
    let author2 = app.commands.current_author();
    assert_ne!(author1, author2);
    host.tree = old_tree;
    assert!(host.tree.accepts(new_tab1));
    host.event(&mut app, req(new_tab1, Action::Click, None));
    assert_eq!(app.window().tabs().len(), 1);
    assert!(app.commands.is_open());

    // 5) Rebuild for serial-2, filter with SetValue, verify stale filtered-out row
    // is rejected, then Click enabled ViewGrid row to execute it.
    paint_all(&mut app, &mut host);
    let query2 = a11y::id(&format!("{author2}Query"));
    let results2 = a11y::id(&format!("{author2}Results"));
    let new_tab2 = a11y::item_id(results2, CommandId::NewTab as usize);
    let grid2 = a11y::item_id(results2, CommandId::ViewGrid as usize);

    let pre_filter_tree = Host::frame(&app);
    host.event(
        &mut app,
        req(
            query2,
            Action::SetValue,
            Some(ActionData::Value("grid view".into())),
        ),
    );
    assert_eq!(app.commands.listed_ids(), vec![CommandId::ViewGrid as u32]);

    // Stale click on NewTab (no longer listed after SetValue) is rejected.
    host.tree = pre_filter_tree;
    assert!(host.tree.accepts(new_tab2));
    host.event(&mut app, req(new_tab2, Action::Click, None));
    assert_eq!(app.window().tabs().len(), 1);
    assert!(app.commands.is_open());

    // Fresh Click on ViewGrid executes cleanly.
    paint_all(&mut app, &mut host);
    host.event(&mut app, req(grid2, Action::Focus, None));
    assert_eq!(app.commands.selected_id(), Some(CommandId::ViewGrid as u32));
    host.event(&mut app, req(grid2, Action::Click, None));
    assert!(!app.commands.is_open());
    assert_eq!(app.details.view(), View::Grid);

    no_launch(app, calls);
}
