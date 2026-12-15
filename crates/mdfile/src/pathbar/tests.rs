use super::*;
use mdshared_text::Bitmap;
use mdshared_ui::{gfx::Gfx, theme::LIGHT};

fn address() -> AddressBar {
    let mut a = AddressBar::new(Skin::look_a(), NetServices::default());
    a.show(FolderPath::new(
        PathRoot::Drive('D'),
        vec!["Projects".into(), "mdfile".into()],
    ));
    a
}

fn render(a: &mut AddressBar) -> Bitmap {
    let mut image = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.0);
    let skin = Skin::look_a();
    let area = Rect::new(0.0, 0.0, 1280.0, 800.0);
    p.fill(area, LIGHT.page);
    p.fill(skin.bar_rect(area.w), LIGHT.bar);
    a.draw(&mut p, &LIGHT, skin, area, true);
    image
}

fn key(a: &mut AddressBar, k: KeyName) -> Option<Action> {
    let r = a.bar.key(&a.layout, &k, Mods::default(), None, false);
    a.handle(r, Instant::now())
}

fn suggestions(a: &mut AddressBar) {
    let id = a.bar.completion_request().unwrap();
    a.receive(
        Request::Complete(id),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: ["mdedit", "mdfile", "mdhub", "mdmail", "mdview"]
                .map(String::from)
                .to_vec(),
        }),
    );
}

#[test]
fn debounce_to_worker_then_enter_and_cancel_before_delivery() {
    let mut a = address();
    let (tx, rx) = std::sync::mpsc::channel();
    a.start(move || {
        let _ = tx.send(());
    });
    let root = parse_address(env!("CARGO_MANIFEST_DIR"), None, &env).unwrap();
    a.show(root.as_folder().unwrap().clone());
    a.bar.begin_edit();
    let now = Instant::now();
    for draft in ["s", "sr"] {
        let r = a.bar.set_field_text(draft);
        a.handle(r, now);
        a.poll(now);
        assert!(a.lookup.deadline().is_none());
    }
    let due = a.debounce.unwrap();
    a.poll(due);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    a.poll(due);
    assert_eq!(a.bar.completions()[0].label, "src");
    render(&mut a);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Enter);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let Some(Action::Navigate(dest)) = a.poll(Instant::now()) else {
        panic!()
    };
    assert_eq!(dest.folder, root.as_folder().unwrap().join_segment("src"));
    a.bar.set_field_text("Cargo.toml");
    key(&mut a, KeyName::Enter);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    key(&mut a, KeyName::Escape);
    assert!(a.poll(Instant::now()).is_none());
    assert_eq!(a.base(), &root);
}

#[test]
fn shell_suggestions_never_launch_a_virtual_folder() {
    let mut a = address();
    let (tx, rx) = std::sync::mpsc::channel();
    a.start(move || {
        let _ = tx.send(());
    });
    for (draft, count) in [("shell:do", 2), ("shell:control", 1)] {
        a.bar.begin_edit_with(draft);
        a.complete(Instant::now());
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(a.poll(Instant::now()).is_none());
        assert_eq!(a.bar.completions().len(), count);
    }
    assert_eq!(a.bar.completions()[0].detail, "opens in Explorer");
}

#[test]
fn look_a_09_render_has_field_focus_and_five_drawn_rows() {
    let mut a = address();
    a.bar.begin_edit();
    a.bar.set_field_text(r"D:\Projects\md");
    suggestions(&mut a);
    render(&mut a);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Down);
    let bmp = render(&mut a);
    if std::env::var_os("MDFILE_ADDRESS_SPECIMEN").is_some() {
        bmp.write_png(std::path::Path::new("address-specimen.png"))
            .unwrap();
    }
    let rgb = |x: usize, y: usize| {
        let i = (1280 * y + x) * 4;
        [bmp.pixels[i + 2], bmp.pixels[i + 1], bmp.pixels[i]]
    };
    assert_eq!(rgb(164, 60), LIGHT.accent);
    assert_eq!(rgb(540, 60), LIGHT.field);
    assert_eq!(rgb(550, 60), LIGHT.bar);
    assert_eq!(rgb(350, 134), LIGHT.hover);
    for row in 0..5 {
        let y = 102 + row * 32;
        assert_eq!(rgb(188, y), Skin::look_a().folder_light);
    }
    assert!((260..276).any(|y| (180..530).any(|x| rgb(x, y) != LIGHT.popup)));
}

#[test]
fn select_all_down_tab_then_escape_and_click_away() {
    let mut a = address();
    render(&mut a);
    let r = a.layout.empty_rect();
    a.bar.press(&a.layout, r.cx(), r.cy());
    assert_eq!(a.bar.field().selected_text(), r"D:\Projects\mdfile");
    a.bar.set_field_text(r"D:\Projects\md");
    suggestions(&mut a);
    render(&mut a);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Tab);
    assert_eq!(a.bar.text(), r"D:\Projects\mdfile\");
    assert!(a.debounce.is_some());
    key(&mut a, KeyName::Escape);
    assert!(a.debounce.is_none());
    assert!(!a.bar.is_editing());
    a.bar.begin_edit();
    a.bar.press(&a.layout, 50.0, 500.0);
    assert!(!a.bar.is_editing());
}

#[test]
fn repeated_query_rejects_stale_reply_and_missing_target_offers_explicit_search() {
    let mut a = address();
    a.bar.begin_edit_with("old");
    let old = a.bar.completion_request().unwrap();
    a.bar.set_field_text("new");
    a.bar.set_field_text("old");
    a.receive(
        Request::Complete(old),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: vec!["old".into()],
        }),
    );
    assert!(a.bar.completions().is_empty());
    a.receive(Request::Submit, Err(io::ErrorKind::NotFound.into()));
    assert_eq!(a.bar.text(), "old");
    assert_eq!(a.bar.message().unwrap().0, "No such folder");
    assert!(a.bar.extra_row().is_some());
    render(&mut a);
    key(&mut a, KeyName::Down);
    assert!(matches!(key(&mut a,KeyName::Enter),Some(Action::Search(s)) if s=="old"));
}

#[test]
fn sibling_and_collapsed_segments_keep_absolute_depth() {
    let mut a = address();
    render(&mut a);
    let r = a.layout.chevron_rect(2).unwrap();
    let response = a.bar.press(&a.layout, r.cx(), r.cy());
    let Event::ChevronOpened(depth, id) = response.event().unwrap() else {
        panic!()
    };
    assert_eq!(depth, 2);
    a.receive(
        Request::Menu(id),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: vec!["mdview".into()],
        }),
    );
    render(&mut a);
    key(&mut a, KeyName::Down);
    let Some(Action::Navigate(dest)) = key(&mut a, KeyName::Enter) else {
        panic!()
    };
    assert_eq!(dest.folder.to_path_string(), r"D:\Projects\mdview");
    a.show(FolderPath::new(
        PathRoot::Drive('D'),
        vec!["very long directory".into(); 10],
    ));
    render(&mut a);
    let first = a.layout.hidden_segments().start;
    let r = a.layout.overflow_rect().unwrap();
    a.bar.press(&a.layout, r.cx(), r.cy());
    render(&mut a);
    key(&mut a, KeyName::Down);
    let Some(Action::Navigate(dest)) = key(&mut a, KeyName::Enter) else {
        panic!()
    };
    assert_eq!(dest.folder.segments().len(), first);
}

#[test]
fn only_unambiguous_address_shortcuts_take_focus() {
    let mut m = Mods::default();
    assert!(shortcut(KeyName::F(4), m));
    m.alt = true;
    assert!(!shortcut(KeyName::F(4), m));
    assert!(shortcut(KeyName::Char('d'), m));
    m.ctrl = true;
    assert!(!shortcut(KeyName::Char('d'), m));
    m.alt = false;
    assert!(shortcut(KeyName::Char('l'), m));
}
