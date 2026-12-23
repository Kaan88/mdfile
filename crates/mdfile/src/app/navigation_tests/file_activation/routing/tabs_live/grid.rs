use super::*;
use crate::gridview::Size;
use mdfile_core::{
    listing::{Column, Sort},
    state::{ScrollState, TabDescriptor},
};

fn start(label: &str, count: usize) -> (Fixture, MdfileApp, Host, mpsc::Receiver<PathBuf>) {
    let (fixture, mut app, rx, base, drives) = isolated(label);
    app.state.process.caches.net = NetServices::with_classifier(drives);
    let calls = fake(&mut app);
    for n in 0..count {
        fs::write(fixture.0.join(format!("row{n:03}")), []).unwrap();
    }
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    if count > 256 {
        ctrl(&mut host, &mut app, KeyName::Char('a'), false);
    }
    ctrl(&mut host, &mut app, KeyName::Char('2'), true);
    host.paint_rows(&mut app);
    host.event(&mut app, Event::PointerMove { x: 300., y: 155. });
    (fixture, app, host, calls)
}

fn position(app: &MdfileApp) -> ScrollState {
    let TabDescriptor::Folder(tab) = &app.window().active_tab().active_pane().unwrap().descriptor
    else {
        panic!()
    };
    assert_eq!(tab.view, View::Grid);
    app.details
        .tab_state(app.pane.as_ref().unwrap(), tab.clone())
        .scroll
}

fn wheel(host: &mut Host, app: &mut MdfileApp, dy: f32, zoom: bool) {
    host.mods.ctrl = zoom;
    app.route_event(
        host,
        &Event::Wheel {
            dx: 0.,
            dy,
            precise: false,
        },
    );
}

fn press(host: &mut Host, app: &mut MdfileApp, x: f32, clicks: u32) {
    let y = 155.;
    let button = Button::Left;
    host.event(
        app,
        Event::Press {
            button,
            clicks,
            x,
            y,
        },
    );
    host.event(app, Event::Release { button, x, y });
}

pub(super) fn view_button(host: &mut Host, app: &mut MdfileApp, index: usize, down: bool) {
    let r = app
        .skin
        .status_view(app.skin.status_views(host.size), index);
    let (x, y, button) = (r.cx(), r.cy(), Button::Left);
    let event = if down {
        Event::Press {
            x,
            y,
            button,
            clicks: 1,
        }
    } else {
        Event::Release { x, y, button }
    };
    host.event(app, event);
}

#[test]
fn status_view_switch_requires_a_current_paint_and_complete_click() {
    let (_fixture, mut app, mut host, calls) = start("status-view-switch", 6);
    press(&mut host, &mut app, 400., 1);
    assert_eq!(app.details.activation_row(), Some(1));
    view_button(&mut host, &mut app, 0, true);
    host.event(&mut app, enter());
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.view(), View::Grid);
    assert!(!app.tabs.file_pending);

    view_button(&mut host, &mut app, 0, true);
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.activation_row(), Some(1));

    view_button(&mut host, &mut app, 0, true);
    host.event(&mut app, preedit());
    assert!(app.details.composing());
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.view(), View::Grid);
    host.event(&mut app, Event::ImeDisabled);

    view_button(&mut host, &mut app, 0, true);
    host.size.0 = 1140.;
    host.event(&mut app, Event::Resize { w: 1140., h: 800. });
    title_only(&mut app, &mut host);
    view_button(&mut host, &mut app, 0, false);
    view_button(&mut host, &mut app, 0, true);
    host.paint_rows(&mut app);
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.view(), View::Grid);

    for (index, view) in [(0, View::Details), (1, View::Grid)] {
        view_button(&mut host, &mut app, index, true);
        assert_ne!(app.details.view(), view);
        view_button(&mut host, &mut app, index, false);
        assert_eq!(app.details.view(), view);
        let saved = &app.window().active_tab().active_pane().unwrap().descriptor;
        assert!(matches!(saved, TabDescriptor::Folder(tab) if tab.view == view));
    }
    host.paint_rows(&mut app);
    host.event(&mut app, enter());
    assert!(!app.tabs.file_pending);
    no_launch(app, calls);
}

#[test]
fn disabled_status_buttons_need_a_new_enabled_paint() {
    let (_fixture, mut app, mut host, calls) = start("status-view-enable", 6);
    ctrl(&mut host, &mut app, KeyName::Char('l'), false);
    assert!(app.address.active());
    host.paint_rows(&mut app);
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    assert!(!app.address.active());
    title_only(&mut app, &mut host);
    view_button(&mut host, &mut app, 0, true);
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.view(), View::Grid);

    host.paint_rows(&mut app);
    view_button(&mut host, &mut app, 0, true);
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.view(), View::Details);
    no_launch(app, calls);
}

#[test]
fn status_hover_does_not_take_a_held_navigation_button() {
    let (_fixture, mut app, mut host, calls) = start("status-view-hover-owner", 6);
    app.pressed.press(Target::Nav(Control::Refresh));
    let r = app.skin.status_view(app.skin.status_views(host.size), 0);
    host.event(
        &mut app,
        Event::PointerMove {
            x: r.cx(),
            y: r.cy(),
        },
    );
    assert!(!matches!(app.hover, Some(Target::View(_))));
    assert!(app.pressed.is(&Target::Nav(Control::Refresh)));
    app.release_press(&mut host);
    host.event(
        &mut app,
        Event::PointerMove {
            x: r.cx(),
            y: r.cy(),
        },
    );
    assert_eq!(app.hover, Some(Target::View(View::Details)));
    host.size.0 = 1140.;
    host.event(&mut app, Event::Resize { w: 1140., h: 800. });
    assert!(!matches!(app.hover, Some(Target::View(_))));
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn status_accessibility_click_cannot_cross_folder_visits() {
    use accesskit::{Action, ActionRequest, TreeId};
    let (fixture, mut app, mut host, calls) = start("status-view-visit", 6);
    fs::write(fixture.0.join("child/item"), []).unwrap();
    let parent_button = tabs_a11y::painted_target(&mut host, &mut app, "Details view");
    let old_tree = Host::frame(&app);
    let child = app
        .address
        .base()
        .as_folder()
        .unwrap()
        .join_segment("child");
    app.navigate(&mut host, folder(child));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    host.tree = old_tree;
    assert!(host.tree.accepts(parent_button));
    let click = |target_node| {
        Event::Action(ActionRequest {
            target_node,
            action: Action::Click,
            target_tree: TreeId::ROOT,
            data: None,
        })
    };
    host.event(&mut app, click(parent_button));
    assert_eq!(app.details.view(), View::Grid);
    let child_button = tabs_a11y::painted_target(&mut host, &mut app, "Details view");
    assert_ne!(child_button, parent_button);
    host.event(&mut app, click(child_button));
    assert_eq!(app.details.view(), View::Details);
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn accessible_status_controls_preserve_modal_ownership_and_reject_old_targets() {
    use accesskit::{Action, ActionRequest, TreeId};
    let (fixture, mut app, mut host, calls) = start("status-view-ui", 6);
    fs::write(fixture.0.join("child/item"), []).unwrap();
    let child = app
        .address
        .base()
        .as_folder()
        .unwrap()
        .join_segment("child");
    app.navigate(&mut host, folder(child));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    let click = |target_node| {
        Event::Action(ActionRequest {
            target_node,
            action: Action::Click,
            target_tree: TreeId::ROOT,
            data: None,
        })
    };
    let details = tabs_a11y::painted_target(&mut host, &mut app, "Details view");
    let old_tree = Host::frame(&app);
    let row = tabs_a11y::painted_target(&mut host, &mut app, "item");
    view_button(&mut host, &mut app, 0, true);
    host.event(
        &mut app,
        Event::Action(ActionRequest {
            target_node: row,
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            data: None,
        }),
    );
    view_button(&mut host, &mut app, 0, false);
    assert_eq!(app.details.view(), View::Grid);

    app.open_history(&mut host);
    host.event(&mut app, click(details));
    assert_eq!(app.details.view(), View::Grid);
    assert!(app.history_menu.is_some());
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    host.event(&mut app, click(details));
    assert_eq!(app.details.view(), View::Details);
    let grid = tabs_a11y::painted_target(&mut host, &mut app, "Grid view");
    host.event(&mut app, click(grid));
    assert_eq!(app.details.view(), View::Grid);
    // The host can still serve the earlier tree for a frame.
    host.tree = old_tree;
    assert!(host.tree.accepts(details));
    host.event(&mut app, click(details));
    assert_eq!(app.details.view(), View::Grid);
    no_launch(app, calls);
}

#[test]
fn status_view_buttons_use_look_a_geometry_at_supported_scales() {
    use mdshared_ui::theme::{DARK, LIGHT};
    let (_fixture, mut app, mut host, _calls) = start("status-view-render", 6);
    let buttons = app.skin.status_views(host.size);
    assert_eq!(buttons, Rect::new(1180., 777.5, 92., 20.));
    for (name, pal) in [("light", LIGHT), ("dark", DARK)] {
        app.pal = pal;
        for (view, index) in [(View::Details, 0), (View::Grid, 1), (View::Tree, 2)] {
            app.details.set_view(view);
            for (percent, scale) in [(100, 1.), (125, 1.25), (150, 1.5)] {
                let (w, h) = host.size;
                let mut image = mdshared_text::Bitmap::new((w * scale) as _, (h * scale) as _);
                let mut p = Painter::new(&mut image, &mut host.gfx, scale);
                app.draw_content(&mut p, host.size, true, Instant::now());
                let selected = app.skin.status_view(buttons, index);
                let x = ((selected.x + 4.) * scale).round() as usize;
                let y = (selected.cy() * scale).round() as usize;
                let i = 4 * (y * image.width as usize + x);
                assert_eq!(
                    [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]],
                    pal.on
                );
                if let Some(path) = std::env::var_os("MDFILE_STATUS_RENDERS") {
                    image
                        .write_png(
                            &PathBuf::from(path)
                                .join(format!("status-{view:?}-{name}-{percent}.png")),
                        )
                        .unwrap();
                }
            }
        }
    }
}

#[test]
fn rejected_grid_navigation_cannot_open_pre_reflow_file() {
    for (view, key_name) in [(View::Grid, KeyName::Right), (View::Details, KeyName::Down)] {
        for sidebar in [false, true] {
            let (_fixture, mut app, mut host, calls) =
                start(&format!("dropped-nav-{view:?}-{sidebar}"), 6);
            if view == View::Details {
                ctrl(&mut host, &mut app, KeyName::Char('1'), true);
                host.paint_rows(&mut app);
                host.click(&mut app, 1, 1);
            } else {
                press(&mut host, &mut app, 400., 1);
            }
            assert_eq!(app.details.activation_row(), Some(1));
            assert!(!app.details_disarmed);
            if sidebar {
                ctrl(&mut host, &mut app, KeyName::Char('b'), false);
            } else {
                host.size.0 = 1140.;
                host.event(&mut app, Event::Resize { w: 1140., h: 800. });
            }
            title_only(&mut app, &mut host);
            host.event(&mut app, key(key_name.clone(), Mods::default()));
            host.paint_rows(&mut app);
            host.event(&mut app, enter());
            assert!(!app.tabs.file_pending, "{view:?} sidebar={sidebar}");
            assert!(app.details_disarmed);
            assert_eq!(app.details.activation_row(), Some(1));
            host.event(&mut app, key(key_name.clone(), Mods::default()));
            assert_eq!(app.details.activation_row(), Some(2));
            assert!(!app.details_disarmed);
            no_launch(app, calls);
        }
    }
}

#[test]
fn back_from_details_uses_departed_grid_name_without_grid_offsets() {
    let (fixture, mut app, mut host, calls) = start("grid-back-details", 160);
    fs::write(fixture.0.join("child").join("item"), []).unwrap();
    wheel(&mut host, &mut app, -1593., false);
    host.paint_rows(&mut app);
    let grid = position(&app);
    assert_ne!(grid.offset, 0.);
    let base = app.address.base().as_folder().unwrap().clone();
    app.navigate(&mut host, folder(base.join_segment("child")));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    ctrl(&mut host, &mut app, KeyName::Char('1'), true);
    assert_eq!(app.details.view(), View::Details);
    app.control(&mut host, Control::Back);
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    let pane = app.pane.as_ref().unwrap();
    let tab = Tab {
        folder: base,
        view: View::Details,
        sort: pane.sort(),
    };
    let details = app.details.tab_state(pane, tab).scroll;
    assert_eq!(details.top, grid.top);
    assert_eq!(details.offset, 0.);
    assert_eq!(details.vertical, 80. * 28.);
    no_launch(app, calls);
}

#[test]
fn injected_reader_restores_grid_before_the_first_batch() {
    let (fixture, mut app, _, base, _) = isolated("injected-grid-view");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    let tab = Tab {
        folder: base,
        view: View::Grid,
        sort: Sort {
            column: Column::Name,
            descending: true,
        },
    };
    let mut store = open_store(&fixture);
    store
        .set_tabs(&[TabDescriptor::Folder(tab.clone())], 0)
        .unwrap();
    store.shutdown(STORE_WAIT).unwrap();
    *app.session.test_store() = Some(open_store(&fixture));
    app.start_visit(&mut host);
    assert_eq!(app.details.view(), tab.view);
    host.drain_until(&mut app, ready);
    assert_eq!(app.pane.as_ref().unwrap().sort(), tab.sort);
    assert_eq!(app.details.view(), tab.view);
    app.session
        .test_store()
        .take()
        .unwrap()
        .shutdown(STORE_WAIT)
        .unwrap();
    no_launch(app, calls);
}

#[test]
fn grid_bursts_accumulate_and_reflows_keep_the_original_anchor() {
    let (_fixture, mut app, mut host, calls) = start("grid-burst", 160);
    for _ in 0..4 {
        host.event(&mut app, key(KeyName::Right, Mods::default()));
    }
    assert_eq!(app.details.activation_row(), Some(3));
    press(&mut host, &mut app, 300., 1);
    assert_eq!(app.details.activation_row(), Some(3));
    host.paint_rows(&mut app);
    host.event(&mut app, enter());
    assert!(app.details_disarmed);
    for _ in 0..3 {
        wheel(&mut host, &mut app, -531., false);
    }
    host.paint_rows(&mut app);
    let original = position(&app);
    assert_eq!(original.vertical, 1593.);
    assert_eq!(original.top.as_deref(), Some("row079".as_ref()));
    for _ in 0..2 {
        wheel(&mut host, &mut app, 1., true);
    }
    assert_eq!(app.details.grid_size(), Size::Huge);
    host.paint_rows(&mut app);
    for _ in 0..2 {
        wheel(&mut host, &mut app, -1., true);
        host.paint_rows(&mut app);
    }
    assert_eq!(position(&app), original);
    for w in [1140., 1280.] {
        host.size.0 = w;
        host.event(&mut app, Event::Resize { w, h: 800. });
        host.paint_rows(&mut app);
    }
    assert_eq!(position(&app), original);
    press(&mut host, &mut app, 300., 1);
    assert_eq!(app.details.activation_row(), Some(80));
    no_launch(app, calls);
}

#[test]
fn grid_rejected_reflow_press_cannot_complete_double_click_or_arm_enter() {
    for (sidebar, double) in [(false, false), (false, true), (true, false), (true, true)] {
        let (_fixture, mut app, mut host, calls) =
            start(&format!("grid-drop-{sidebar}-{double}"), 6);
        press(&mut host, &mut app, 400., 1);
        assert_eq!(app.details.activation_row(), Some(1));
        if sidebar {
            ctrl(&mut host, &mut app, KeyName::Char('b'), false);
        } else {
            host.size.0 = 1140.;
            host.event(&mut app, Event::Resize { w: 1140., h: 800. });
        }
        title_only(&mut app, &mut host);
        let file_x = if sidebar { 150. } else { 400. };
        press(&mut host, &mut app, if double { file_x } else { 300. }, 1);
        assert!(app.details_disarmed);
        host.paint_rows(&mut app);
        assert_eq!(app.details.activation_row(), Some(1));
        // The rejected press is neither a new first click nor permission
        // to invoke the file that was selected before the reflow.
        if double {
            press(&mut host, &mut app, file_x, 2);
        } else {
            host.event(&mut app, enter());
            assert!(app.details_disarmed);
        }
        assert_eq!(app.details.activation_row(), Some(1));
        assert!(!app.tabs.file_pending);
        host.event(&mut app, Event::PointerMove { x: file_x, y: 155. });
        wheel(&mut host, &mut app, 1., true);
        assert_eq!(app.details.grid_size(), Size::Large);
        press(&mut host, &mut app, 300., 1);
        assert!(app.details_disarmed);
        host.event(&mut app, traversal(KeyName::Tab, false));
        assert_eq!(app.region(), Region::Address);
        assert!(app.details_disarmed);
        host.event(&mut app, traversal(KeyName::Tab, true));
        assert_eq!(app.region(), Region::Rows);
        assert!(!app.details.header_active());
        host.paint_rows(&mut app);
        host.event(&mut app, enter());
        assert!(app.details_disarmed);
        assert!(!app.tabs.file_pending);
        no_launch(app, calls);
    }
}

#[test]
fn grid_hidden_sort_remaps_anchor_before_duplicate_reopen_and_eviction() {
    let (fixture, mut app, mut host, calls) = start("grid-hidden-sort", 320);
    assert_eq!(app.details.selection().len(), 321);
    wheel(&mut host, &mut app, -1593., false);
    host.paint_rows(&mut app);
    let original = position(&app);
    let id = app.window().active_tab().id();
    let resume = app.details.pause_worker();
    let sort = Sort {
        column: Column::Name,
        descending: true,
    };
    app.pane.as_mut().unwrap().set_sort(sort, Instant::now());
    host.drain_until(&mut app, |a| a.details.pending());
    ctrl(&mut host, &mut app, KeyName::Char('t'), false);
    resume.send(()).unwrap();
    let until = Instant::now() + STORE_WAIT;
    while app.tabs.has_hidden_worker() {
        assert!(Instant::now() < until);
        app.sync_tabs(&mut host, Instant::now(), false);
        std::thread::yield_now();
    }
    app.tab_command(&mut host, TabCommand::Duplicate(id));
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    let remapped = position(&app);
    assert_eq!(remapped.top, original.top);
    assert_eq!(remapped.offset, original.offset);
    assert_eq!(remapped.vertical, 30. * 158. + 13.);
    let copy = app.window().active_tab().id();
    app.tab_command(&mut host, TabCommand::Close(copy));
    app.tab_command(&mut host, TabCommand::Reopen);
    host.drain_until(&mut app, ready);
    host.paint_rows(&mut app);
    assert_eq!(position(&app), remapped);
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    assert!(!app.window().tabs()[0].is_resident());
    for i in 0..8 {
        fs::write(fixture.0.join(format!("zzz{i}")), []).unwrap();
    }
    app.tab_command(&mut host, TabCommand::Activate(id));
    host.drain_until(&mut app, ready);
    while app.details.pending() {
        assert!(Instant::now() < until);
        app.schedule_details(&mut host);
        std::thread::yield_now();
    }
    host.paint_rows(&mut app);
    let restored = position(&app);
    assert_eq!(restored.top, original.top);
    assert_eq!(restored.offset, original.offset);
    assert_eq!(restored.vertical, remapped.vertical + 158.);
    assert_eq!(app.details.selection().len(), 321);
    no_launch(app, calls);
}
