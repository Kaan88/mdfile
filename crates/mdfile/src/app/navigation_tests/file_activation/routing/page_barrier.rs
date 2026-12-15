use super::*;

fn paint(host: &mut Host, app: &mut MdfileApp, title_only: bool) {
    let mut image = mdshared_text::Bitmap::new(host.size.0 as _, host.size.1 as _);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    if title_only {
        p.clip(app.skin.title_rect(host.size.0));
    }
    app.draw_content(&mut p, host.size, true, Instant::now());
}

#[test]
fn press_after_loading_frame_disarms_restored_folder() {
    restored_folder_press(false);
}

#[test]
fn press_dismissing_address_before_repaint_disarms_restored_folder() {
    restored_folder_press(true);
}

fn restored_folder_press(edit_address: bool) {
    let (fixture, mut app, rx, base, _) = isolated(&format!("page-barrier-restore-{edit_address}"));
    let calls = fake(&mut app);
    fs::write(fixture.0.join("alpha"), []).unwrap();
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    host.click(&mut app, 0, 1);
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    host.event(&mut app, key(KeyName::Char('t'), ctrl));
    let deadline = app.window().next_eviction().unwrap();
    app.sync_tabs(&mut host, deadline, false);
    host.event(&mut app, key(KeyName::Tab, ctrl));
    assert!(app.pane.as_ref().unwrap().phase().is_loading());
    paint(&mut host, &mut app, false);
    assert!(!app.tabs.awaiting_paint);
    host.drain_until(&mut app, |a| {
        matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
    });
    assert!(app.page_blocks_details());
    if edit_address {
        host.edit_address(&mut app);
    }
    assert!(!app.details_disarmed);
    host.click(&mut app, 1, 1);
    assert!(!app.address.active());
    host.paint_rows(&mut app);
    assert_eq!(app.details.activation_row(), Some(0));
    host.event(&mut app, enter());
    assert_eq!(app.address.base().as_folder(), Some(&base));
    assert!(app.details_disarmed);
    host.click(&mut app, 0, 1);
    host.event(&mut app, enter());
    assert_eq!(
        app.address.base().as_folder(),
        Some(&base.join_segment("child"))
    );
    no_launch(app, calls);
}

#[cfg(feature = "a11y")]
#[test]
fn retry_waits_for_page_coverage_after_reflow() {
    let (_fixture, mut app, _rx, base, _) = isolated("page-barrier-retry");
    let calls = fake(&mut app);
    let mut host = Host::new(&mut app);
    app.begin_navigation(folder(base.join_segment("missing")), None, Instant::now());
    host.drain_until(&mut app, |a| {
        matches!(a.pane.as_ref().unwrap().phase(), PanePhase::Failed(_))
    });
    paint(&mut host, &mut app, false);
    host.tree = Host::frame(&app);
    let generation = app.pane.as_ref().unwrap().generation();
    let retry = a11y::id(&format!("Listing.{}.Failed.Retry", generation.get()));
    assert!(host.tree.accepts(retry));
    app.pages.geometry_changed();
    paint(&mut host, &mut app, true);
    let click = || {
        Event::Action(accesskit::ActionRequest {
            target_node: retry,
            action: accesskit::Action::Click,
            target_tree: accesskit::TreeId::ROOT,
            data: None,
        })
    };
    host.event(&mut app, click());
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Failed(_)
    ));
    assert!(!Host::frame(&app).accepts(retry));
    paint(&mut host, &mut app, false);
    host.event(&mut app, click());
    assert!(app.pane.as_ref().unwrap().phase().is_loading());
    no_launch(app, calls);
}

#[test]
fn title_damage_cannot_enable_cancel() {
    let (_fixture, mut app, rx, base, _) = isolated("page-barrier-cancel");
    let calls = fake(&mut app);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    let now = Instant::now();
    app.begin_navigation(folder(base.join_segment("child")), None, now);
    app.pane
        .as_mut()
        .unwrap()
        .tick(now + Duration::from_secs(2));
    paint(&mut host, &mut app, true);
    host.event(&mut app, key(KeyName::Tab, Mods::default()));
    host.event(&mut app, enter());
    assert!(app.pane.as_ref().unwrap().phase().is_loading());
    #[cfg(feature = "a11y")]
    assert!(!Host::frame(&app).accepts(a11y::id("Listing.Page")));
    paint(&mut host, &mut app, false);
    assert!(app.pages.has_controls());
    host.event(&mut app, enter());
    assert!(matches!(
        app.pane.as_ref().unwrap().phase(),
        PanePhase::Ready { .. }
    ));
    no_launch(app, calls);
}
