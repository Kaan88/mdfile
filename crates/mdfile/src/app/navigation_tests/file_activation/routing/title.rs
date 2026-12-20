use super::*;

fn home() -> (MdfileApp, Host) {
    let mut app = MdfileApp::new(
        Skin::look_a(),
        false,
        StartupTrace::new(Instant::now(), false),
        RunOptions::default(),
        Arc::new(AtomicI32::new(0)),
    );
    let host = Host::new(&mut app);
    (app, host)
}

fn paint(app: &mut MdfileApp, host: &mut Host) -> mdshared_text::Bitmap {
    let mut image = mdshared_text::Bitmap::new(host.size.0 as _, host.size.1 as _);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_title(&mut p, host.size.0, "Files", true);
    let (ime, _) = app.draw_content(&mut p, host.size, true, Instant::now());
    if app.title.modal() {
        assert!(ime.is_none());
    }
    #[cfg(feature = "a11y")]
    {
        app.layout_title_nodes(host.size.0);
        host.tree = Host::frame(app);
    }
    image
}

fn down(x: f32, button: Button) -> Event {
    Event::Press {
        x,
        y: 23.,
        button,
        clicks: 2,
    }
}

fn up(x: f32, button: Button) -> Event {
    Event::Release { x, y: 23., button }
}

fn click(app: &mut MdfileApp, host: &mut Host, x: f32, button: Button) {
    assert!(
        app.route_event(host, &down(x, button)),
        "fell through to drag at {x}"
    );
    assert!(app.route_event(host, &up(x, button)));
}

fn ctrl(app: &mut MdfileApp, host: &mut Host, name: KeyName) {
    host.event(
        app,
        key(
            name,
            Mods {
                ctrl: true,
                ..Default::default()
            },
        ),
    );
}

#[test]
fn title_ink_hover_and_client_gestures() {
    let (mut app, mut host) = home();
    let first = app.window().active_tab().id();
    let image = paint(&mut app, &mut host);
    let pixel = |x: usize| &image.pixels[4 * (23 * 1280 + x)..][..3];
    assert_ne!(pixel(58), pixel(680));
    assert!(!app.route_event(&mut host, &down(680., Button::Left)));
    click(&mut app, &mut host, 249., Button::Left);
    let second = app.window().active_tab().id();
    assert_ne!(first, second);
    let before = paint(&mut app, &mut host);
    host.event(&mut app, Event::PointerMove { x: 100., y: 23. });
    let after = paint(&mut app, &mut host);
    let row = 4 * (23 * 1280 + 50);
    assert_ne!(
        &before.pixels[row..row + 720],
        &after.pixels[row..row + 720]
    );
    click(&mut app, &mut host, 100., Button::Left);
    assert_eq!(app.window().active_tab().id(), first);
    paint(&mut app, &mut host);
    assert!(app.route_event(&mut host, &down(100., Button::Left)));
    assert!(app.route_event(&mut host, &Event::PointerMove { x: 313., y: 200. }));
    assert!(app.route_event(&mut host, &up(310., Button::Left)));
    assert_eq!(app.window().active_index(), 1);
    assert_eq!(app.window().active_tab().id(), first);
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 210., Button::Left);
    assert_eq!(app.window().tabs().len(), 1);
    assert_eq!(app.window().active_tab().id(), first);
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 249., Button::Left);
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 310., Button::Middle);
    assert_eq!(app.window().active_tab().id(), first);
}

#[test]
fn capture_cannot_survive_switch_or_geometry_loss() {
    let (mut app, mut host) = home();
    ctrl(&mut app, &mut host, KeyName::Char('t'));
    paint(&mut app, &mut host);
    host.event(&mut app, down(100., Button::Left));
    ctrl(&mut app, &mut host, KeyName::Tab);
    assert!(!app.title.busy());
    paint(&mut app, &mut host);
    host.event(&mut app, up(310., Button::Left));
    assert_eq!(app.window().active_index(), 0);
    for loss in [
        Event::Resize { w: 1280., h: 810. },
        Event::Scale(1.25),
        Event::PressLost {
            button: Button::Middle,
        },
        key(KeyName::Escape, Mods::default()),
        Event::Focus(false),
    ] {
        paint(&mut app, &mut host);
        host.event(&mut app, down(100., Button::Middle));
        assert!(app.title.busy());
        host.event(&mut app, loss);
        assert!(!app.title.busy());
        assert!(app.route_event(&mut host, &up(100., Button::Middle)));
        assert_eq!(app.window().tabs().len(), 2);
    }
}

#[test]
fn tab_drag_across_selected_file_and_menu_enter_do_not_dispatch() {
    let (fixture, mut app, rx, base, _) = isolated("title-routing");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint(&mut app, &mut host);
    host.click(&mut app, 1, 1);
    let intent = input(&mut app, enter()).unwrap();
    let button = Button::Left;
    assert!(app.route_event(&mut host, &down(100., button)));
    let (x, y) = (530., 158.);
    assert!(app.route_event(&mut host, &Event::PointerMove { x, y }));
    assert!(app.route_event(&mut host, &Event::Release { x, y, button }));
    assert_eq!(app.details.selection().single(), Some(1));
    click(&mut app, &mut host, 100., Button::Right);
    app.activate_file(intent, true, host.sender()).unwrap();
    paint(&mut app, &mut host);
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 2);
    no_launch(app, calls);
}

#[test]
fn popup_pointer_owns_both_edges_and_cancels_composition() {
    let (mut app, mut host) = home();
    paint(&mut app, &mut host);
    host.edit_address(&mut app);
    host.event(&mut app, preedit());
    assert!(app.address.composing());
    click(&mut app, &mut host, 100., Button::Right);
    assert!(!app.address.active());
    assert!(!app.address.composing());
    assert!(host.ime_clears > 0);
    paint(&mut app, &mut host);
    let button = Button::Left;
    // Move to new window is disabled. The popup consumes both halves
    // even when the pointer is released over a different control.
    assert!(app.route_event(
        &mut host,
        &Event::Press {
            x: 180.,
            y: 94.,
            button,
            clicks: 1
        }
    ));
    assert!(!app.title.modal());
    assert!(app.route_event(
        &mut host,
        &Event::Release {
            x: 520.,
            y: 140.,
            button
        }
    ));
    assert_eq!(app.window().tabs().len(), 1);
    assert!(app.route_event(&mut host, &Event::Text("late".into())));
    click(&mut app, &mut host, 100., Button::Right);
    paint(&mut app, &mut host);
    assert!(app.route_event(
        &mut host,
        &Event::Press {
            x: 180.,
            y: 60.,
            button,
            clicks: 1
        }
    ));
    assert_eq!(app.window().tabs().len(), 2);
    assert!(app.route_event(
        &mut host,
        &Event::Release {
            x: 180.,
            y: 60.,
            button
        }
    ));
}

#[test]
fn modal_context_and_scrolling_overflow_activate_snapshot_ids() {
    let (mut app, mut host) = home();
    host.size = (640., 380.);
    let first = app.window().active_tab().id();
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 100., Button::Right);
    paint(&mut app, &mut host);
    ctrl(&mut app, &mut host, KeyName::Char('t'));
    assert_eq!(app.window().tabs().len(), 1);
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 2);
    assert!(!app.title.modal());
    for _ in 2..40 {
        ctrl(&mut app, &mut host, KeyName::Char('t'));
    }
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 395., Button::Left);
    paint(&mut app, &mut host);
    assert!(app.title.modal());
    for _ in 1..40 {
        host.event(&mut app, key(KeyName::Up, Mods::default()));
    }
    paint(&mut app, &mut host);
    host.event(&mut app, enter());
    assert_eq!(app.window().active_tab().id(), first);
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 65., Button::Right);
    paint(&mut app, &mut host);
    // Disabled Move to new window is skipped.
    for _ in 0..3 {
        host.event(&mut app, key(KeyName::Down, Mods::default()));
    }
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 1);
    assert_eq!(app.window().active_tab().id(), first);
}

#[test]
fn drag_enter_cannot_open_the_selected_file() {
    let (fixture, mut app, rx, base, _) = isolated("title-enter");
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    paint(&mut app, &mut host);
    host.click(&mut app, 1, 1);
    assert_eq!(app.details.selection().single(), Some(1));
    host.event(&mut app, down(100., Button::Left));
    host.event(&mut app, Event::PointerMove { x: 110., y: 23. });
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    assert!(app.route_event(&mut host, &up(100., Button::Left)));
    no_launch(app, calls);
}

fn three() -> (MdfileApp, Host) {
    let (mut app, mut host) = home();
    for _ in 0..2 {
        ctrl(&mut app, &mut host, KeyName::Char('t'));
    }
    ctrl(&mut app, &mut host, KeyName::Tab);
    paint(&mut app, &mut host);
    assert_eq!(app.window().active_index(), 0);
    (app, host)
}

#[test]
fn stale_middle_close_waits_for_full_title_paint() {
    let (mut app, mut host) = three();
    let c = app.window().tabs()[2].id();
    click(&mut app, &mut host, 300., Button::Middle);
    assert_eq!(app.window().tabs()[1].id(), c);
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    p.clip(Rect::new(0., 40., 1280., 760.));
    app.draw_title(&mut p, host.size.0, "Files", true);
    app.draw_content(&mut p, host.size, true, Instant::now());
    assert!(app.route_event(&mut host, &down(300., Button::Middle)));
    paint(&mut app, &mut host);
    assert!(app.route_event(&mut host, &up(300., Button::Middle)));
    assert_eq!(app.window().tabs().len(), 2);
    click(&mut app, &mut host, 300., Button::Middle);
    assert_eq!(app.window().tabs().len(), 1);
}

#[test]
fn stale_reorder_cannot_close_the_new_occupant() {
    let (mut app, mut host) = three();
    let c = app.window().tabs()[2].id();
    host.event(&mut app, down(300., Button::Left));
    host.event(&mut app, up(480., Button::Left));
    assert_eq!(app.window().tabs()[1].id(), c);
    click(&mut app, &mut host, 300., Button::Middle);
    assert_eq!(app.window().tabs().len(), 3);
}

#[test]
fn stale_geometry_cannot_close_a_tab() {
    let (mut app, mut host) = three();
    host.size = (640., 380.);
    host.event(&mut app, Event::Resize { w: 640., h: 380. });
    click(&mut app, &mut host, 300., Button::Middle);
    assert_eq!(app.window().tabs().len(), 3);
}

#[test]
fn consumed_presses_break_the_window_double_click_chain() {
    let (mut app, mut host) = home();
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 100., Button::Left);
    assert_eq!(host.forgotten, 1);
    click(&mut app, &mut host, 100., Button::Right);
    paint(&mut app, &mut host);
    assert_eq!(host.forgotten, 2);
    click(&mut app, &mut host, 700., Button::Left);
    assert!(!app.title.modal());
    assert_eq!(host.forgotten, 3);
    assert!(!app.route_event(&mut host, &down(700., Button::Left)));
    assert_eq!(host.forgotten, 3);
}

#[cfg(feature = "a11y")]
#[test]
fn overflow_stays_below_caption_and_announces_absolute_positions() {
    let (mut app, mut host) = home();
    host.size = (640., 380.);
    for _ in 1..40 {
        ctrl(&mut app, &mut host, KeyName::Char('t'));
    }
    paint(&mut app, &mut host);
    let nodes = |app: &MdfileApp| {
        let mut tree = a11y::Tree::new(a11y::id("root"));
        app.build_nodes(&mut tree, "Files", 1.);
        tree
    };
    click(&mut app, &mut host, 395., Button::Left);
    paint(&mut app, &mut host);
    let mut tree = nodes(&app);
    let menu = a11y::id("TabMenu-1");
    let bounds = tree.get_mut(menu).unwrap().bounds().unwrap();
    assert!(
        bounds.y0 >= app.skin.title_h as f64 && bounds.y1 <= 380.,
        "{bounds:?}"
    );
    assert_eq!(
        tree.get_mut(a11y::item_id(menu, 0)).unwrap().label(),
        Some("40 tabs")
    );
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    for position in [39, 0, 1] {
        paint(&mut app, &mut host);
        let mut tree = nodes(&app);
        let list = tree.get_mut(a11y::id("TitleTabs")).unwrap();
        assert_eq!(list.size_of_set(), Some(40));
        let id = app.window().active_tab().id();
        let active = tree
            .get_mut(a11y::id(&format!("Title-Body({id:?})")))
            .unwrap();
        assert_eq!(active.position_in_set(), Some(position));
        ctrl(&mut app, &mut host, KeyName::Tab);
    }
}

#[cfg(feature = "a11y")]
#[test]
fn windows_expand_opens_the_active_tab_menu() {
    let (mut app, mut host) = three();
    let first = app.window().active_tab().id();
    let target_node = a11y::id(&format!("Title-Menu({first:?})"));
    assert!(host.tree.accepts(target_node));
    let mut tree = a11y::Tree::new(a11y::id("root"));
    app.build_nodes(&mut tree, "Files", 1.);
    let node = tree.get_mut(target_node).unwrap();
    assert_eq!(node.is_expanded(), Some(false));
    assert_eq!(node.has_popup(), Some(accesskit::HasPopup::Menu));
    let invoke = |action| {
        Event::Action(accesskit::ActionRequest {
            action,
            target_node,
            target_tree: accesskit::TreeId::ROOT,
            data: None,
        })
    };
    host.event(&mut app, invoke(accesskit::Action::Expand));
    assert!(app.title.modal());
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    paint(&mut app, &mut host);
    host.event(&mut app, invoke(accesskit::Action::Click));
    assert!(app.title.modal());
    host.event(&mut app, enter());
    assert_eq!(app.window().tabs().len(), 4);
    assert_eq!(app.window().active_index(), 1);
    paint(&mut app, &mut host);
    host.event(&mut app, invoke(accesskit::Action::Click));
    assert!(!app.title.modal());
}

#[test]
fn wheel_scroll_blocks_stale_popup_clicks_until_painted() {
    stale_popup_click(Event::Wheel {
        dx: 0.,
        dy: 2000.,
        precise: false,
    });
}

#[test]
fn keyboard_wrap_blocks_stale_popup_clicks_until_painted() {
    stale_popup_click(key(KeyName::Down, Mods::default()));
}

fn stale_popup_click(scroll: Event) {
    let (mut app, mut host) = home();
    host.size = (640., 380.);
    for _ in 1..40 {
        ctrl(&mut app, &mut host, KeyName::Char('t'));
    }
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 395., Button::Left);
    paint(&mut app, &mut host);
    // Wheel-to-top shows the count heading; keyboard wrap reveals the
    // first enabled row at the top instead. Aim at the second tab in each.
    let y = if matches!(scroll, Event::Wheel { .. }) {
        116.
    } else {
        90.
    };
    host.event(&mut app, scroll);
    let (x, button) = (450., Button::Left);
    let press = Event::Press {
        x,
        y,
        button,
        clicks: 1,
    };
    let release = Event::Release { x, y, button };
    for clipped in [false, true] {
        if clipped {
            let mut image = mdshared_text::Bitmap::new(640, 380);
            let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
            p.clip(Rect::new(0., 0., 640., 80.));
            app.draw_content(&mut p, host.size, true, Instant::now());
        }
        host.event(&mut app, Event::PointerMove { x, y });
        assert!(app.route_event(&mut host, &press));
        assert_eq!(app.window().active_index(), 39);
        assert!(app.title.modal());
        if clipped {
            paint(&mut app, &mut host);
        }
        assert!(app.route_event(&mut host, &release));
        assert_eq!(app.window().active_index(), 39);
    }
    assert!(app.route_event(&mut host, &press));
    assert!(app.route_event(&mut host, &release));
    assert_eq!(app.window().active_index(), 1);
    assert!(!app.title.modal());
}

#[test]
fn overflow_wheel_clears_offscreen_enter_target() {
    let (mut app, mut host) = home();
    host.size = (640., 380.);
    for _ in 1..40 {
        ctrl(&mut app, &mut host, KeyName::Char('t'));
    }
    paint(&mut app, &mut host);
    click(&mut app, &mut host, 395., Button::Left);
    paint(&mut app, &mut host);
    host.event(&mut app, key(KeyName::Up, Mods::default()));
    paint(&mut app, &mut host);
    host.event(
        &mut app,
        Event::Wheel {
            dx: 0.,
            dy: 2000.,
            precise: false,
        },
    );
    paint(&mut app, &mut host);
    host.event(&mut app, enter());
    assert_eq!(app.window().active_index(), 39);
    assert!(app.title.modal());
    host.event(&mut app, key(KeyName::Down, Mods::default()));
    host.event(&mut app, enter());
    assert!(!app.title.modal());
}

#[cfg(feature = "a11y")]
#[test]
fn served_nodes_only_and_modal_recheck_before_next_frame() {
    use accesskit::Action;
    let (mut app, mut host) = home();
    let action = |author: &str, action| {
        Event::Action(accesskit::ActionRequest {
            action,
            target_node: a11y::id(author),
            target_tree: accesskit::TreeId::ROOT,
            data: None,
        })
    };
    let plus = || action("Title-Plus", Action::Click);
    host.event(&mut app, plus());
    assert_eq!(app.window().tabs().len(), 1);
    paint(&mut app, &mut host);
    let first = app.window().active_tab().id();
    host.event(&mut app, plus());
    paint(&mut app, &mut host);
    let tab = format!("Title-Body({first:?})");
    host.event(&mut app, action(&tab, Action::Click));
    assert_eq!(app.window().active_tab().id(), first);
    paint(&mut app, &mut host);
    host.event(&mut app, action(&tab, Action::ShowContextMenu));
    assert!(app.title.modal());
    host.event(&mut app, plus());
    assert_eq!(app.window().tabs().len(), 2);
    paint(&mut app, &mut host);
    assert!(!host.tree.accepts(a11y::id(&tab)));
    let duplicate = || {
        Event::Action(accesskit::ActionRequest {
            action: Action::Click,
            target_node: a11y::item_id(a11y::id("TabMenu-1"), 0),
            target_tree: accesskit::TreeId::ROOT,
            data: None,
        })
    };
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    host.event(&mut app, plus());
    assert_eq!(app.window().tabs().len(), 2);
    click(&mut app, &mut host, 100., Button::Right);
    host.event(&mut app, duplicate());
    assert!(app.title.modal(), "old row must not select in new popup");
    paint(&mut app, &mut host);
    host.event(
        &mut app,
        Event::Action(accesskit::ActionRequest {
            action: Action::Click,
            target_node: a11y::item_id(a11y::id("TabMenu-2"), 0),
            target_tree: accesskit::TreeId::ROOT,
            data: None,
        }),
    );
    assert_eq!(app.window().tabs().len(), 3);
}
