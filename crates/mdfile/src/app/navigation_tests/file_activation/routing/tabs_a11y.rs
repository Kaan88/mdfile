use super::*;
use crate::app::tabs::TabCommand;
use accesskit::{ActionRequest, NodeId, TreeId};

fn painted_target(host: &mut Host, app: &mut MdfileApp, label: &str) -> NodeId {
    let mut image = mdshared_text::Bitmap::new(1280, 800);
    let mut painter = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut painter, host.size, true, Instant::now());
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let focus = app.build_nodes(&mut tree, "Files", 1.);
    let (id, _) = tree
        .end(focus)
        .nodes
        .into_iter()
        .find(|(_, node)| node.label() == Some(label))
        .unwrap();
    assert!(tree.accepts(id));
    host.tree = tree;
    id
}

fn click(target_node: NodeId) -> Event {
    Event::Action(ActionRequest {
        target_node,
        action: accesskit::Action::Click,
        target_tree: TreeId::ROOT,
        data: None,
    })
}

fn exercise(explorer: bool) {
    let (fixture, mut app, rx, base, _) = isolated(if explorer {
        "tabs-explorer"
    } else {
        "tabs-row"
    });
    let calls = fake(&mut app);
    fs::create_dir(fixture.0.join("other")).unwrap();
    let label = if explorer {
        "Open in Explorer"
    } else {
        for dir in ["child", "other"] {
            fs::write(fixture.0.join(dir).join("same"), []).unwrap();
        }
        "same"
    };
    app.begin_navigation(folder(base.join_segment("child")), None, Instant::now());
    finish(&mut app, &rx);
    let generation = app.pane.as_ref().unwrap().generation();
    let mut host = Host::new(&mut app);
    let a = painted_target(&mut host, &mut app, label);
    let mut old_tree = Host::frame(&app);
    app.tab_command(
        &mut host,
        TabCommand::Background(base.join_segment("other")),
    );
    for cmd in [TabCommand::Next, TabCommand::Previous] {
        app.tab_command(&mut host, cmd);
        host.drain_until(&mut app, |app| {
            matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
        });
        assert_eq!(app.pane.as_ref().unwrap().generation(), generation);
        let current = painted_target(&mut host, &mut app, label);
        // Even if the host still serves A's tree just after the new paint,
        // the active pane must independently reject A's target.
        std::mem::swap(&mut host.tree, &mut old_tree);
        assert!(host.tree.accepts(a));
        host.event(&mut app, click(a));
        assert!(app.details.selection().is_empty());
        assert!(!app.pages.recovery_pending());
        std::mem::swap(&mut host.tree, &mut old_tree);
        host.event(&mut app, click(a));
        assert!(app.details.selection().is_empty());
        assert!(!app.pages.recovery_pending());
        assert!(!host.tree.accepts(a));
        host.event(&mut app, click(current));
        if explorer {
            assert!(app.pages.recovery_pending());
        } else {
            assert_eq!(app.details.selection().single(), Some(0));
        }
    }
    no_launch(app, calls);
}

#[test]
fn delayed_tab_row_click_cannot_select_after_switch_or_return() {
    exercise(false);
}

#[test]
fn delayed_tab_explorer_click_cannot_dispatch_after_switch_or_return() {
    exercise(true);
}
