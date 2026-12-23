use super::*;
use mdfile_core::{
    address::{NoEnv, parse_address},
    listing::real::real_pane_listing,
    net::NetServices,
};
use mdshared_text::Bitmap;
use mdshared_ui::{
    gfx::{Gfx, Painter, rgb},
    theme::LIGHT,
};
use std::{fs, path::PathBuf, sync::mpsc, time::Duration};

pub(crate) struct Fixture(pub(crate) PathBuf);
impl Fixture {
    pub(crate) fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("mdfile-details-{label}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    pub(crate) fn pane(&self) -> (RealPaneListing, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut pane = real_pane_listing(&NetServices::default(), move || {
            let _ = tx.try_send(());
        });
        pane.navigate(
            parse_address(self.0.to_str().unwrap(), None, &NoEnv).unwrap(),
            Instant::now(),
        );
        (pane, rx)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn finish(d: &mut Details, pane: &mut RealPaneListing, rx: &mpsc::Receiver<()>) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let now = Instant::now();
        assert!(now < until, "stalled: {:?}", pane.phase());
        let update = pane.poll(now);
        if update.changed {
            d.update(pane, update);
        }
        if matches!(pane.phase(), PanePhase::Ready { .. }) && !pane.view_pending() {
            assert!(pane.view_error().is_none());
            d.layout((1280., 800.), pane.row_count());
            return;
        }
        let at = pane.next_deadline().unwrap_or(until).min(until);
        let _ = rx.recv_timeout(at.saturating_duration_since(now));
    }
}

fn key(name: KeyName, mods: Mods) -> KeyPress {
    KeyPress {
        name: Some(name),
        mods,
        text: None,
        repeat: false,
    }
}

pub(crate) fn specimen(label: &str) -> (impl Drop, Details, RealPaneListing) {
    let root = Fixture::new(label);
    for dir in [
        ".git", ".github", "crates", "docs", "ref", "target", "tests",
    ] {
        fs::create_dir(root.0.join(dir)).unwrap();
    }
    for (name, kb) in [
        (".gitignore", 1),
        ("AGENTS.md", 19),
        ("build.rs", 2),
        ("Cargo.lock", 151),
        ("Cargo.toml", 2),
        ("CHANGELOG.md", 98),
        ("LICENSE", 2),
        ("mdfile.ico", 67),
        ("mdfile-0.1.0-x64.zip", 2184),
        ("mdfile.exe - Shortcut.lnk", 2),
        ("README.md", 6),
        ("rust-toolchain.toml", 1),
        ("screenshot-details-dark.png", 412),
        ("screenshot-details-light.png", 388),
        ("SECURITY.md", 1),
        ("startup-trace-2026-12-10.csv", 14),
    ] {
        fs::File::create_new(root.0.join(name))
            .unwrap()
            .set_len(kb * 1024)
            .unwrap();
    }
    let (mut pane, rx) = root.pane();
    pane.set_show_hidden(true, Instant::now());
    let skin = Skin::look_a();
    let mut d = Details::new(skin);
    finish(&mut d, &mut pane, &rx);
    assert_eq!(pane.row_count(), 23);
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    for i in [8, 12, 17] {
        d.selected.edit().click(i, ctrl);
    }
    d.keyboard = true;
    d.pointer = (500., 410.);
    (root, d, pane)
}

#[test]
fn look_a_fixture_and_real_hit_boxes() {
    let (_root, mut d, mut pane) = specimen("render");
    let skin = Skin::look_a();
    let mut gfx = Gfx::new();
    for pal in [LIGHT, mdshared_ui::theme::DARK] {
        for scale in [1., 1.25, 1.5] {
            let width = (1280. * scale) as usize;
            let mut image = Bitmap::new(width as _, (800. * scale) as _);
            let mut p = Painter::new(&mut image, &mut gfx, scale);
            p.fill(Rect::new(0., 0., 1280., 800.), pal.page);
            p.fill(skin.bar_rect(1280.), pal.bar);
            crate::navigation::draw(&mut p, skin, &pal, [true, false, true, true], None, None);
            d.draw(&mut p, &pal, Some(&pane), true, None);
            if let Some(path) = std::env::var_os("MDFILE_DETAILS_SPECIMEN") {
                let mut path = PathBuf::from(path);
                if pal.dark || scale != 1. {
                    path.set_extension(format!(
                        "{}-{}.png",
                        if pal.dark { "dark" } else { "light" },
                        (scale * 100.) as usize
                    ));
                }
                image.write_png(&path).unwrap();
            }
            let pixel = |x: usize, y: usize| {
                let i = (width * y + x) * 4;
                [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
            };
            // Compare reference geometry in device pixels; file dates are masked.
            let dev = |v: usize| (v as f32 * scale).round() as usize;
            assert_eq!(pixel(dev(500), dev(340)), pal.on);
            assert_eq!(
                pixel(dev(500), dev(410)),
                skin.row_hover[usize::from(pal.dark)]
            );
            assert_eq!(pixel(dev(500), dev(592)), pal.accent);
            assert_eq!(pixel(dev(240), dev(114) - 1), pal.line);
            assert_eq!(pixel(dev(40), dev(774)), pal.line);
            // Both narrow and wide sizes end at x=1266 (allow glyph side bearings).
            for row in [8, 10] {
                let right = (dev(1186)..dev(1276))
                    .rev()
                    .find(|&x| {
                        (dev(120 + row * 28)..dev(140 + row * 28))
                            .any(|y| pixel(x, y) != pixel(dev(500), y))
                    })
                    .unwrap();
                assert!(
                    (dev(1261)..=dev(1267)).contains(&right),
                    "{right} at {scale}"
                );
            }
            if scale == 1. && !pal.dark {
                assert_eq!(pixel(240, 113), LIGHT.line);
                assert_eq!(pixel(239, 113), LIGHT.page);
                assert_eq!(pixel(846, 98), LIGHT.line);
                assert_eq!(pixel(500, 339), LIGHT.page);
                assert_eq!(pixel(500, 340), rgb(0xdce7f6));
                assert_eq!(pixel(244, 354), LIGHT.on);
                assert_eq!(pixel(1275, 354), LIGHT.on);
                assert_eq!(pixel(1276, 354), LIGHT.page);
                assert_eq!(pixel(500, 410), rgb(0xececec));
                assert_eq!(pixel(500, 592), LIGHT.accent);
                assert_eq!(pixel(500, 593), LIGHT.on);
                assert_eq!(pixel(20, 774), LIGHT.line);
                assert_eq!(pixel(20, 775), LIGHT.bar);
            }
        }
    }
    assert_eq!(d.hits.len(), 23);
    for x in [260., 278.] {
        d.pointer = (x, 130.);
        d.press(Button::Left, 1, Mods::default());
        assert!(d.deferred.is_none());
        assert_eq!(d.selection().single(), Some(0));
    }
    d.pointer = (620., 130.);
    d.press(Button::Left, 1, Mods::default());
    assert!(d.deferred.is_some());
    d.pointer = (680., 190.);
    d.release(&mut pane, Instant::now());
    assert_eq!(d.selection().iter().collect::<Vec<_>>(), vec![0, 1, 2]);
    d.jump("s", Instant::now());
    d.tick(&mut pane, Instant::now());
    let first = d.selection().single().unwrap();
    d.jump("s", Instant::now());
    d.tick(&mut pane, Instant::now());
    assert_ne!(d.selection().single(), Some(first));
    assert!(
        pane.row(first)
            .unwrap()
            .name
            .to_string_lossy()
            .starts_with('s')
    );
}

#[test]
fn header_and_marquee_cancel_autoscroll_and_round_trip() {
    let root = Fixture::new("widths");
    let mut d = Details::new(Skin::look_a());
    let (mut pane, _rx) = root.pane();
    let now = Instant::now();
    let plain = Mods::default();
    d.pointer = (846., 100.);
    d.press(Button::Left, 1, plain);
    d.pointer.0 -= 50.;
    d.release(&mut pane, now);
    assert_eq!(d.table.spans()[0].w, 552.);
    let shift = Mods {
        shift: true,
        ..plain
    };
    d.key(&mut pane, &key(KeyName::Right, shift), now);
    assert_eq!(d.table.spans()[0].w, 562.);
    let path = root.0.join("test.ini");
    d.widths.start(path.clone(), || {});
    d.widths.save(&d.table, 0);
    d.widths.drain().unwrap();
    assert!(path.is_file());
    let mut restored = Details::new(Skin::look_a());
    let (tx, rx) = mpsc::channel();
    restored.widths.start(path, move || {
        tx.send(()).unwrap();
    });
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    restored.loaded();
    restored.widths.drain().unwrap();
    assert_eq!(restored.table.spans()[0].w, 562.);
    d.widths = Default::default();
    d.pointer = (806., 100.);
    d.press(Button::Left, 2, plain);
    assert_eq!(d.table.spans()[0].w, 602.);
    d.layout((1280., 800.), 500);
    d.reveal(1);
    d.pointer = (620., 160.);
    d.press(Button::Left, 1, plain);
    d.input(
        &mut pane,
        &Event::PointerMove { x: 700., y: 790. },
        plain,
        now,
    );
    assert!(d.tick(&mut pane, now));
    d.tick(&mut pane, now + Duration::from_millis(30));
    assert!(d.rows.scroll > 0.);
    assert!(d.selection().len() > 10);
    d.key(&mut pane, &key(KeyName::Escape, plain), now);
    assert_eq!(d.selection().single(), Some(1));
    assert!(!d.tick(&mut pane, now));
}

#[test]
fn streamed_selection_uses_arrival_order_not_previous_committed_order() {
    let root = Fixture::new("stream");
    for name in ["one", "two", "three"] {
        fs::File::create_new(root.0.join(name)).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let now = Instant::now();
        assert!(now < until);
        let update = pane.poll(now);
        if let Some(map) = &update.provisional_remap {
            // Complete can arrive alongside all the batches. Reproduce selecting
            // the first streamed item before handing that update to Details.
            let expected = map.get(0).unwrap();
            d.provisional = true;
            d.layout((1280., 800.), map.len());
            d.reveal(0);
            d.update(&pane, update);
            assert!(!d.provisional);
            assert_eq!(d.selection().single(), Some(expected));
            break;
        }
        assert!(!matches!(pane.phase(), PanePhase::Ready { .. }));
        let at = pane.next_deadline().unwrap_or(until).min(until);
        let _ = rx.recv_timeout(at.saturating_duration_since(now));
    }
}

#[test]
fn worker_chains_views_and_never_overwrites_a_new_click() {
    let root = Fixture::new("worker");
    for n in 0..350 {
        fs::File::create_new(root.0.join(format!("file{n}"))).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.reveal(10);
    d.selected.edit().click(
        310,
        Mods {
            shift: true,
            ..Default::default()
        },
    );
    d.rows.scroll = 50. * 28. + 5.;
    for _ in 0..2 {
        pane.toggle_sort(Column::Name, Instant::now());
        finish(&mut d, &mut pane, &rx);
        assert!(d.pending());
        drain(&mut d, &mut pane);
    }
    assert_eq!(d.selection().len(), 301);
    assert_eq!(d.selection().anchor(), Some(10));
    assert_eq!(d.selection().cursor(), Some(310));
    assert_eq!(d.rows.scroll, 1405.);
    pane.toggle_sort(Column::Name, Instant::now());
    finish(&mut d, &mut pane, &rx);
    assert!(d.pending());
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    let now = Instant::now();
    d.input(
        &mut pane,
        &Event::Press {
            x: 640.,
            y: 130.,
            button: Button::Left,
            clicks: 1,
        },
        ctrl,
        now,
    );
    d.input(
        &mut pane,
        &Event::Release {
            x: 640.,
            y: 130.,
            button: Button::Left,
        },
        ctrl,
        now,
    );
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().len(), 300);
    assert!(!d.selection().contains(299));
    assert_eq!(d.selection().anchor(), Some(299));
    pane.toggle_sort(Column::Name, now);
    finish(&mut d, &mut pane, &rx);
    assert!(d.pending());
    let shift = Mods {
        shift: true,
        ..Default::default()
    };
    d.input(
        &mut pane,
        &Event::Key(key(KeyName::Down, shift)),
        shift,
        now,
    );
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().anchor(), Some(50));
    assert_eq!(d.selection().cursor(), Some(51));
    assert_eq!(d.selection().len(), 2);
    d.selected.edit().select_all(350);
    pane.toggle_sort(Column::Name, Instant::now());
    finish(&mut d, &mut pane, &rx);
    assert!(d.pending());
    d.reveal(3);
    assert!(!d.tick(&mut pane, Instant::now()));
    assert_eq!(d.selection().single(), Some(3));
}

#[test]
fn header_grips_move_sort_and_reveal_under_overflow() {
    let root = Fixture::new("grips");
    fs::write(root.0.join("a"), [1, 2]).unwrap();
    fs::write(root.0.join("b"), [0]).unwrap();
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let plain = Mods::default();
    let now = Instant::now();
    for k in [1, 2] {
        let edge = |d: &Details| d.table.cell(d.grid(d.header), k).right();
        let x = edge(&d);
        d.pointer = (x, 95.);
        d.press(Button::Left, 1, plain);
        d.pointer.0 -= 20.;
        d.release(&mut pane, now);
        assert_eq!(edge(&d), x - 20.);
        d.key(
            &mut pane,
            &key(
                KeyName::Right,
                Mods {
                    shift: true,
                    ..plain
                },
            ),
            now,
        );
        assert_eq!(edge(&d), x - 10.);
        d.pointer = (edge(&d), 95.);
        d.press(Button::Left, 2, plain);
        assert_eq!(edge(&d), x);
    }
    d.table.set_width(0, 1700.);
    d.layout((640., 420.), 100_000);
    assert!(d.horizontal().is_some());
    d.focus_column(2);
    d.key(&mut pane, &key(KeyName::Enter, plain), now);
    assert_eq!(pane.sort().column, Column::Name);
    d.key(&mut pane, &key(KeyName::Right, plain), now);
    let size = d.table.cell(d.grid(d.header), 3);
    assert_eq!(size.right(), d.header.right());
    d.pointer = (size.cx(), size.cy());
    d.press(Button::Left, 1, plain);
    d.release(&mut pane, now);
    assert_eq!(pane.sort().column, Column::Size);
    finish(&mut d, &mut pane, &rx);
    assert_eq!(pane.row(0).unwrap().name, "b");
    d.focus_column(0);
    assert_eq!(d.across, 0.);
    d.key(&mut pane, &key(KeyName::Enter, plain), now);
    assert_eq!(pane.sort().column, Column::Name);
}

#[test]
fn unreadable_widths_survive_close_and_latest_resize_wins() {
    let root = Fixture::new("protect");
    let path = root.0.join("details.ini");
    let mut d = Details::new(Skin::look_a());
    fs::write(&path, [0xff]).unwrap();
    d.widths.start(path.clone(), || {});
    d.widths.save(&d.table, 0);
    assert!(matches!(d.widths.drain(), Err(widths::CloseError::Read(_))));
    assert_eq!(fs::read(&path).unwrap(), [0xff]);
    fs::remove_file(&path).unwrap();
    d.widths.start(path.clone(), || {});
    for w in 200..300 {
        d.table.set_width(0, w as f32);
        d.widths.save(&d.table, 0);
    }
    d.widths.drain().unwrap();
    assert!(fs::read_to_string(&path).unwrap().contains("0=299"));
}

#[test]
fn typeahead_timeslices_and_focus_or_capture_invalidates_ime() {
    let mut search = jump::Jump::default();
    let now = Instant::now();
    search.push("z", now);
    let calls = std::cell::Cell::new(0);
    assert_eq!(
        search.step(100_000, None, |_| {
            calls.set(calls.get() + 1);
            "file".into()
        }),
        None
    );
    assert!(search.pending() && calls.get() <= 4096);
    search.reset();
    assert!(!search.pending());
    let root = Fixture::new("ime");
    for s in ["aa", "ab", "b"] {
        fs::write(root.0.join(s), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let plain = Mods::default();
    assert!(d.ime().is_some());
    for event in [
        Event::Text("a".into()),
        Event::Key(KeyPress {
            name: None,
            mods: Mods {
                shift: true,
                ..plain
            },
            text: None,
            repeat: false,
        }),
        Event::Text("B".into()),
    ] {
        d.input(&mut pane, &event, plain, now);
        drain(&mut d, &mut pane);
    }
    assert_eq!(d.selection().single(), Some(1));
    d.input(&mut pane, &Event::Focus(false), plain, now);
    d.input(&mut pane, &Event::Text("b".into()), plain, now);
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().single(), Some(2));
    d.pointer = (600., 120.);
    d.press(Button::Left, 1, plain);
    assert!(d.ime().is_none());
    assert!(!d.input(&mut pane, &Event::Text("a".into()), plain, now));
    d.cancel();
    d.input(&mut pane, &Event::Key(key(KeyName::Tab, plain)), plain, now);
    assert!(d.ime().is_none());
    assert!(!d.input(&mut pane, &Event::Text("a".into()), plain, now));
}

#[test]
fn hover_and_scrollbar_share_viewport_without_moving_columns() {
    let mut d = Details::new(Skin::look_a());
    let spans = d.table.spans().to_vec();
    d.layout((1280., 800.), 100_000);
    assert_eq!(d.table.spans(), spans);
    assert_eq!(d.body.w, 1032.);
    d.rows.scroll = 13.5;
    for y in [110., 775.] {
        d.pointer = (350., y);
        assert_eq!(d.hovered_row(), None);
    }
    d.pointer = (350., 116.);
    assert_eq!(d.hovered_row(), Some(0));
    d.pointer = (1270., 120.);
    assert_eq!(d.hovered_row(), None);
    d.press(Button::Left, 1, Mods::default());
    assert!(d.thumb.is_some());
}

fn drain(d: &mut Details, pane: &mut RealPaneListing) {
    let until = Instant::now() + Duration::from_secs(5);
    while d.tick(pane, Instant::now()) {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
}

#[test]
fn bookmark_follows_top_cursor_anchor_and_selection_across_insert_and_delete() {
    let root = Fixture::new("bookmark");
    for i in 0..70 {
        fs::write(root.0.join(format!("row{i:02}")), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.rows.scroll = 20. * 28. + 3.5;
    d.selected.edit().click(26, Mods::default());
    d.selected.edit().click(
        31,
        Mods {
            shift: true,
            ..Default::default()
        },
    );
    d.selected.edit().set_cursor(42);
    let saved = d.depart(&pane).unwrap();
    d.navigation();
    drop(pane);
    fs::write(root.0.join("first"), []).unwrap();
    fs::remove_file(root.0.join("row29")).unwrap();
    let (mut pane, rx) = root.pane();
    finish(&mut d, &mut pane, &rx);
    d.restore(&pane, saved);
    assert_eq!(d.rows.scroll, 21. * 28. + 3.5);
    assert_eq!(d.selection().anchor(), Some(27));
    assert_eq!(d.selection().cursor(), Some(42));
    assert_eq!(
        d.selection().iter().collect::<Vec<_>>(),
        vec![27, 28, 29, 30, 31]
    );
    assert_eq!(pane.row(30).unwrap().name, "row30");
}

#[test]
fn navigation_during_large_sort_and_restore_waits_for_exact_run_storage() {
    let root = Fixture::new("transfer");
    for i in 0..350 {
        fs::write(root.0.join(format!("row{i:03}")), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.selected.edit().select_all(350);
    d.selected.edit().toggle(5);
    pane.toggle_sort(Column::Name, Instant::now());
    finish(&mut d, &mut pane, &rx);
    assert!(d.pending());
    assert!(d.defer_departure());
    drain(&mut d, &mut pane);
    assert!(!d.defer_departure());
    let saved = d.depart(&pane).unwrap();
    d.navigation();
    assert!(!d.pending());
    d.restore(&pane, saved);
    assert!(d.pending());
    assert!(d.defer_departure());
    drain(&mut d, &mut pane);
    let saved = d.depart(&pane).unwrap();
    d.navigation();
    d.restore(&pane, saved);
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().len(), 349);
    assert!(!d.selection().contains(344));
    assert_eq!(d.selection().anchor(), Some(349));
    assert_eq!(d.selection().cursor(), Some(344));
    let saved = d.depart(&pane).unwrap();
    d.restore(&pane, saved);
    d.reveal(0);
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().single(), Some(0));
}

#[test]
fn recheck_enter_requires_selected_cursor() {
    let root = Fixture::new("enter-selected");
    for name in ["alpha", "beta"] {
        fs::create_dir(root.0.join(name)).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    for (name, mods) in [
        (KeyName::Down, ctrl),
        (KeyName::Space, ctrl),
        (
            KeyName::Down,
            Mods {
                shift: true,
                ..Default::default()
            },
        ),
    ] {
        d.reveal(0);
        d.key(&mut pane, &key(name, mods), Instant::now());
        d.key(
            &mut pane,
            &key(KeyName::Enter, Mods::default()),
            Instant::now(),
        );
        assert!(d.take_open().is_none());
    }
    d.reveal(0);
    click(&mut d, &mut pane, 640., 400., Mods::default());
    assert!(d.selection().is_empty());
    d.key(
        &mut pane,
        &key(KeyName::Enter, Mods::default()),
        Instant::now(),
    );
    assert!(d.take_open().is_none());
    d.reveal(1);
    d.key(
        &mut pane,
        &key(KeyName::Enter, Mods::default()),
        Instant::now(),
    );
    assert!(d.take_open().unwrap().matches(&pane, Some(1)));
}

#[test]
fn recheck_fragmented_ctrl_a_queues_only_the_replacement_run() {
    let root = Fixture::new("tight");
    for i in 0..600 {
        fs::write(root.0.join(format!("item{i}")), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    for i in (0..600).step_by(2) {
        d.selected.edit().toggle(i);
    }
    assert!(d.defer_departure());
    assert!(d.pending());
    drain(&mut d, &mut pane);
    assert!(!d.defer_departure());
    assert_eq!(d.selection().ranges().len(), 300);
    d.key(
        &mut pane,
        &key(
            KeyName::Char('a'),
            Mods {
                ctrl: true,
                ..Default::default()
            },
        ),
        Instant::now(),
    );
    let release = d.pause_worker();
    assert!(!d.defer_departure());
    let saved = d.depart(&pane).unwrap();
    assert_eq!(d.selected.charged(), size_of::<std::ops::Range<usize>>());
    release.send(()).unwrap();
    d.restore(&pane, saved);
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().len(), 600);
    assert_eq!(d.selected.charged(), 0);
}

#[test]
fn recheck_pending_sparse_selection_fits_its_own_budget() {
    with_pending("sparse-budget", |d, pane, _| {
        drain(d, pane);
        d.selected.budget_limit(512);
        d.selected.background(|_| {
            let mut selection = Selection::new();
            selection.select_only(32);
            Some(selection)
        });
        if d.defer_departure() {
            drain(d, pane);
        }
        let saved = d.depart(pane).unwrap();
        d.restore(pane, saved);
        drain(d, pane);
        assert_eq!(d.selection().single(), Some(32));
    });
}

impl Details {
    pub(crate) fn route_input(
        &mut self,
        pane: &mut RealPaneListing,
        event: &Event,
        mods: Mods,
        now: Instant,
    ) -> InputEffect {
        self.route_owned_input(pane, event, mods, now, false)
    }

    fn input(
        &mut self,
        pane: &mut RealPaneListing,
        event: &Event,
        mods: Mods,
        now: Instant,
    ) -> bool {
        self.process_input(pane, event, mods, now, false) == InputOutcome::Accepted
    }

    #[cfg(feature = "a11y")]
    pub(crate) fn overflow_for_test(&mut self) {
        self.table.set_width(3, 1700.);
    }

    pub(crate) fn check_join_geometry(&self, left: f32, width: f32) {
        let x = left + self.skin.row_inset;
        assert_eq!(self.header.x, x);
        assert_eq!(self.body.x, x);
        assert_eq!(self.body.right(), width - self.skin.row_inset);
        let (track, _) = self.track().unwrap();
        assert_eq!(track.right(), self.body.right());
        if let Some((track, _)) = self.horizontal() {
            assert_eq!(track.x, x + 2.);
            assert_eq!(track.right(), self.body.right() - 2.);
            assert_eq!(self.body.bottom(), track.y);
        } else {
            assert!(self.table.width() <= self.body.w);
        }
    }

    pub(crate) fn scroll_thumb(&self) -> Rect {
        self.track().unwrap().1
    }
    pub(crate) fn scroll_offset(&self) -> f32 {
        self.rows.scroll
    }

    pub(crate) fn pause_worker(&mut self) -> mpsc::SyncSender<()> {
        self.selected.pause_worker()
    }

    pub(crate) fn queue_current_selection(&mut self) {
        let selection = self.selected.value.clone();
        self.selected.background(move |_| Some(selection));
    }

    #[cfg(feature = "a11y")]
    pub(crate) fn check_full_queue(&self) {
        assert_eq!(self.replay.len(), 128);
        assert_eq!(
            self.selected.error,
            Some("Selection input queue full · Try again")
        );
        assert!(self.first.is_none());
    }
}

#[test]
fn review_inflight_save_keeps_charge_when_visit_dropped() {
    with_pending("lease", |d, pane, _| {
        drain(d, pane);
        let send = d.pause_worker();
        let saved = d.depart(pane).unwrap();
        let reserved = d.selected.charged();
        assert!(reserved > 0);
        drop(saved);
        assert_eq!(d.selected.charged(), reserved);
        assert!(d.defer_departure());
        send.send(()).unwrap();
        d.selected.background(|_| Some(Selection::new()));
        drain(d, pane);
        assert_eq!(d.selected.charged(), 0);
        assert!(!d.defer_departure());
    });
}

#[test]
fn review_budget_evicts_selection_not_scroll_and_accounts_for_worker_results() {
    with_pending("budget", |d, pane, _| {
        drain(d, pane);
        d.selected.budget_limit(17000);
        d.rows.scroll = 140.;
        let first = d.depart(pane).unwrap();
        assert!((1..=17000).contains(&d.selected.charged()));
        // Queue a barrier after packing, without taking the first bookmark.
        d.selected.background(|_| Some(Selection::new()));
        drain(d, pane);
        assert!((8501..17000).contains(&d.selected.charged()));
        d.rows.scroll = 252.;
        d.selected.edit().select_all(300);
        let second = d.depart(pane).unwrap();
        d.selected.background(|_| Some(Selection::new()));
        drain(d, pane);
        assert!(d.selected.charged() <= 17000);
        d.restore(pane, first);
        drain(d, pane);
        assert!(d.selection().is_empty());
        assert_eq!(d.rows.scroll, 140.);
        d.restore(pane, second);
        drain(d, pane);
        assert_eq!(d.selection().len(), 300);
        assert_eq!(d.rows.scroll, 252.);
        assert_eq!(d.selected.charged(), 0);
        d.selected.budget_limit(1024);
        let oversized = d.depart(pane).unwrap();
        assert!(d.selected.charged() <= 1024);
        d.restore(pane, oversized);
        drain(d, pane);
        assert!(d.selection().is_empty());
        assert_eq!(d.rows.scroll, 252.);
        assert_eq!(d.selected.charged(), 0);
    });
}

#[test]
fn review_double_click_must_follow_same_item() {
    let root = Fixture::new("identity");
    for dir in ["alpha", "beta"] {
        fs::create_dir(root.0.join(dir)).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let click = |d: &mut Details, p: &mut RealPaneListing, clicks| {
        for e in [
            Event::Press {
                x: 570.,
                y: 130.,
                button: Button::Left,
                clicks,
            },
            Event::Release {
                x: 570.,
                y: 130.,
                button: Button::Left,
            },
        ] {
            d.route_input(p, &e, Mods::default(), Instant::now());
        }
    };
    click(&mut d, &mut pane, 1);
    pane.toggle_sort(Column::Name, Instant::now());
    finish(&mut d, &mut pane, &rx);
    assert_eq!(pane.row(0).unwrap().name, "beta");
    click(&mut d, &mut pane, 2);
    assert!(d.take_open().is_none());
    click(&mut d, &mut pane, 1);
    for y in [161., 130.] {
        d.route_input(
            &mut pane,
            &Event::PointerMove { x: 570., y },
            Mods::default(),
            Instant::now(),
        );
    }
    click(&mut d, &mut pane, 2);
    assert!(d.take_open().is_none());
    click(&mut d, &mut pane, 1);
    d.blur();
    click(&mut d, &mut pane, 2);
    assert!(d.take_open().is_none());
    click(&mut d, &mut pane, 1);
    click(&mut d, &mut pane, 2);
    assert!(d.take_open().is_some());
}

#[test]
fn review_escape_after_jump_discards_enter_at_old_cursor() {
    let root = Fixture::new("escape-jump");
    fs::create_dir(root.0.join("alpha")).unwrap();
    fs::create_dir(root.0.join("beta")).unwrap();
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.reveal(0);
    let plain = Mods::default();
    for event in [
        Event::Text("b".into()),
        Event::Key(key(KeyName::Enter, plain)),
        Event::Key(key(KeyName::Escape, plain)),
    ] {
        d.route_input(&mut pane, &event, plain, Instant::now());
    }
    drain(&mut d, &mut pane);
    assert!(d.take_open().is_none());
    assert_eq!(d.selection().single(), Some(0));
}

#[test]
fn review_escape_cancels_deferred_enter_but_not_completed_edit() {
    with_pending("cancel-enter", |d, pane, _| {
        let now = Instant::now();
        let ctrl = Mods {
            ctrl: true,
            ..Default::default()
        };
        for event in [
            Event::Press {
                x: 640.,
                y: 130.,
                button: Button::Left,
                clicks: 1,
            },
            Event::Release {
                x: 640.,
                y: 130.,
                button: Button::Left,
            },
        ] {
            d.route_input(pane, &event, ctrl, now);
        }
        for name in [KeyName::Enter, KeyName::Escape] {
            d.route_input(
                pane,
                &Event::Key(key(name, Mods::default())),
                Mods::default(),
                now,
            );
        }
        drain(d, pane);
        assert!(d.take_open().is_none());
        assert_eq!(d.selection().len(), 299);
    });
}

#[test]
fn only_unmodified_row_activation_requests_open() {
    let root = Fixture::new("activation");
    fs::create_dir(root.0.join("folder")).unwrap();
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let now = Instant::now();
    let plain = Mods::default();
    let double = Event::Press {
        x: 540.,
        y: 130.,
        button: Button::Left,
        clicks: 2,
    };
    d.route_input(
        &mut pane,
        &Event::Press {
            x: 540.,
            y: 130.,
            button: Button::Left,
            clicks: 1,
        },
        plain,
        now,
    );
    d.route_input(
        &mut pane,
        &Event::Release {
            x: 540.,
            y: 130.,
            button: Button::Left,
        },
        plain,
        now,
    );
    d.route_input(&mut pane, &double, plain, now);
    assert!(d.take_open().unwrap().matches(&pane, Some(0)));
    for (mods, want) in [
        (
            Mods {
                ctrl: true,
                ..plain
            },
            None,
        ),
        (Mods { alt: true, ..plain }, None),
        (plain, Some(0)),
    ] {
        d.route_input(&mut pane, &Event::Key(key(KeyName::Enter, mods)), mods, now);
        assert_eq!(d.take_open(), Activation::at(&pane, want));
    }
    d.focus_column(0);
    d.route_input(
        &mut pane,
        &Event::Key(key(KeyName::Enter, plain)),
        plain,
        now,
    );
    assert_eq!(d.take_open(), None);
}

fn with_pending(
    label: &str,
    f: impl FnOnce(&mut Details, &mut RealPaneListing, &mpsc::Receiver<()>),
) {
    let root = Fixture::new(label);
    for n in 0..300 {
        fs::File::create_new(root.0.join(format!("row{n}"))).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.selected.edit().select_all(300);
    pane.toggle_sort(Column::Name, Instant::now());
    finish(&mut d, &mut pane, &rx);
    assert!(d.pending());
    d.rows.scroll = 0.;
    f(&mut d, &mut pane, &rx);
}

#[test]
fn review_hover_keeps_consumed_listing_wake_until_sort_is_polled() {
    with_pending("catchup", |d, pane, rx| {
        let mut gate = crate::app::ListingWake::default();
        while rx.try_recv().is_ok() {}
        pane.toggle_sort(Column::Size, Instant::now());
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(gate.poll(pane, d.pending(), Instant::now()).is_none());
        drain(d, pane);
        let now = Instant::now();
        assert!(d.input(
            pane,
            &Event::PointerMove { x: 360., y: 125. },
            Mods::default(),
            now
        ));
        assert_eq!(gate.deadline(pane, d.pending(), now), Some(now));
        // The watcher and sort worker share a one-slot wake channel. The
        // consumed edge can be watch registration, not the completed sort.
        let until = now + Duration::from_secs(5);
        let mut at = now;
        loop {
            let update = gate.poll(pane, d.pending(), at).unwrap();
            assert_eq!(gate.deadline(pane, false, at), pane.next_deadline());
            assert!(pane.view_error().is_none());
            if !pane.view_pending() {
                assert!(update.changed);
                break;
            }
            // Only another real worker wake can authorize a further poll.
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("no wake for the pending Size sort");
            at = Instant::now();
            assert!(at < until, "Size sort stalled");
        }
        assert_eq!(pane.displayed_view().unwrap().sort.column, Column::Size);
    })
}

fn click(d: &mut Details, pane: &mut RealPaneListing, x: f32, y: f32, mods: Mods) {
    let now = Instant::now();
    d.input(
        pane,
        &Event::Press {
            x,
            y,
            button: Button::Left,
            clicks: 1,
        },
        mods,
        now,
    );
    d.input(
        pane,
        &Event::Release {
            x,
            y,
            button: Button::Left,
        },
        mods,
        now,
    );
}

#[test]
fn review_scrollbar_does_not_discard_deferred_ctrl_click() {
    with_pending("ctrlscroll", |d, pane, _| {
        click(
            d,
            pane,
            600.,
            130.,
            Mods {
                ctrl: true,
                ..Default::default()
            },
        );
        let (track, _) = d.track().unwrap();
        click(d, pane, track.cx(), track.cy(), Mods::default());
        drain(d, pane);
        assert_eq!(d.selection().len(), 299);
        assert!(!d.selection().contains(0));
        assert!(d.rows.scroll > 0.);
    });
}

#[test]
fn recheck_reflow_discards_old_hits_without_reordering_keys() {
    for (label, width, left) in [("resize", 900., 240.), ("collapse", 1280., 0.)] {
        with_pending(label, |d, pane, _| {
            let plain = Mods::default();
            d.input(
                pane,
                &Event::Key(key(KeyName::Home, plain)),
                plain,
                Instant::now(),
            );
            click(d, pane, 600., 214., plain);
            d.input(
                pane,
                &Event::Key(key(KeyName::Down, plain)),
                plain,
                Instant::now(),
            );
            click(d, pane, 1230., 97., plain);
            d.reserve((width, 800.), left, pane.row_count());
            drain(d, pane);
            assert_eq!(d.selection().single(), Some(1), "{label}");
            assert_eq!(pane.sort().column, Column::Name);
            assert!(!d.captured());
        });
    }
}

#[test]
fn review_header_follows_deferred_rows_in_input_order() {
    with_pending("ctrlheader", |d, pane, _| {
        click(
            d,
            pane,
            600.,
            130.,
            Mods {
                ctrl: true,
                ..Default::default()
            },
        );
        click(d, pane, 1230., 97., Mods::default());
        drain(d, pane);
        assert_eq!(pane.sort().column, Column::Size);
        assert_eq!(d.header_focus, Some(3));
        assert_eq!(d.selection().len(), 299);
    });
}

#[test]
fn review_repainting_fragmented_selection_reuses_count() {
    let root = Fixture::new("counts");
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.layout((1280., 800.), 100_000);
    d.selected
        .edit()
        .set_band((0..100_000).step_by(2), None, false);
    let first = d.status_text(Some(&pane));
    let scans = d.selected.scans.get();
    for _ in 0..30 {
        assert_eq!(d.status_text(Some(&pane)), first);
    }
    assert_eq!(d.selected.scans.get(), scans);
    d.selected.edit().toggle(1);
    assert_ne!(d.status_text(Some(&pane)), first);
}

#[test]
fn review_completed_input_survives_blur_and_escape_but_unfinished_press_does_not() {
    with_pending("blur", |d, pane, _| {
        let ctrl = Mods {
            ctrl: true,
            ..Default::default()
        };
        click(d, pane, 600., 130., ctrl);
        d.input(
            pane,
            &Event::Key(key(KeyName::Escape, Mods::default())),
            Mods::default(),
            Instant::now(),
        );
        click(d, pane, 600., 158., ctrl);
        d.input(
            pane,
            &Event::Press {
                x: 600.,
                y: 186.,
                button: Button::Left,
                clicks: 1,
            },
            ctrl,
            Instant::now(),
        );
        d.input(pane, &Event::Focus(false), Mods::default(), Instant::now());
        assert!(!d.captured());
        let before = (d.keyboard, d.header_focus);
        drain(d, pane);
        assert_eq!(d.selection().len(), 298);
        assert_eq!(d.selection().first(), Some(2));
        assert_eq!(before, (d.keyboard, d.header_focus));
        assert!(!d.captured());
    });
}

#[test]
fn review_reveal_rows_and_oversized_right_aligned_size() {
    let root = Fixture::new("size");
    fs::write(root.0.join("name"), []).unwrap();
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.table.set_width(3, 900.);
    d.layout((640., 420.), 1);
    d.focus_column(3);
    assert_eq!(d.table.cell(d.grid(d.header), 3).right(), d.header.right());
    for name in [KeyName::Down, KeyName::Tab, KeyName::Escape] {
        d.focus_column(3);
        d.key(&mut pane, &key(name, Mods::default()), Instant::now());
        assert_eq!(d.across, 0.);
    }
    d.scroll_x(900.);
    d.jump("n", Instant::now());
    drain(&mut d, &mut pane);
    assert_eq!(d.across, 0.);
}

#[test]
fn review_delayed_widths_do_not_change_an_active_drag() {
    let root = Fixture::new("latewidths");
    let path = root.0.join("test.ini");
    fs::write(&path, "[details]\n0=400\n").unwrap();
    let mut d = Details::new(Skin::look_a());
    let (tx, rx) = mpsc::channel();
    d.widths.start(path, move || tx.send(()).unwrap());
    d.pointer = (846., 97.);
    d.press(Button::Left, 1, Mods::default());
    d.drag(800.);
    let before = d.table.spans()[0].w;
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    d.loaded();
    assert_eq!(d.table.spans()[0].w, before);
    assert_eq!(d.table.dragging(), Some(0));
    d.blur();
    d.widths.drain().unwrap();
}

#[test]
fn interleave_widths_during_drag_and_after_release_keep_untouched_columns() {
    let root = Fixture::new("widthsmerge");
    for during in [true, false] {
        let path = root.0.join(format!("load-{during}.ini"));
        fs::write(&path, "[details]\n0=400\n1=219\n2=246\n3=139\n").unwrap();
        let mut d = Details::new(Skin::look_a());
        let (tx, rx) = mpsc::channel();
        d.widths.start(path.clone(), move || {
            let _ = tx.send(());
        });
        d.pointer = (846., 97.);
        d.press(Button::Left, 1, Mods::default());
        d.drag(800.);
        if during {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            d.loaded();
            assert_eq!(d.table.spans()[1].w, 150.);
        }
        d.cancel();
        if !during {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            d.loaded();
        }
        let expected = [556., 219., 246., 139.];
        assert_eq!(
            d.table
                .spans()
                .iter()
                .map(|span| span.w)
                .collect::<Vec<_>>(),
            expected
        );
        d.widths.drain().unwrap();
        let mut copy = Details::new(Skin::look_a());
        let (tx, rx) = mpsc::channel();
        copy.widths.start(path, move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        copy.loaded();
        assert_eq!(copy.table.spans(), d.table.spans());
        copy.widths.drain().unwrap();
    }
}

#[test]
fn interleave_close_before_widths_wake_merges_prior_values_on_worker() {
    let root = Fixture::new("earlyclose");
    let path = root.0.join("widths.ini");
    fs::write(&path, "[details]\n0=400\n1=260\n2=270\n3=280\n").unwrap();
    let mut d = Details::new(Skin::look_a());
    d.widths.start(path.clone(), || {});
    d.table.set_width(1, 222.);
    d.widths.save(&d.table, 1);
    d.table.set_width(3, 111.);
    d.widths.save(&d.table, 3);
    d.widths.drain().unwrap();
    let saved = fs::read_to_string(path).unwrap();
    assert_eq!(
        mdshared_app::settings::pairs(&saved).collect::<Vec<_>>(),
        vec![("0", "400"), ("1", "222"), ("2", "270"), ("3", "111")]
    );
}

#[test]
fn interleave_unmoved_divider_does_not_write_defaults() {
    let root = Fixture::new("still");
    let path = root.0.join("widths.ini");
    let original = "[details]\n0=400\n1=228\n";
    fs::write(&path, original).unwrap();
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let (tx, loaded) = mpsc::channel();
    d.widths.start(path.clone(), move || tx.send(()).unwrap());
    d.pointer = (846., 97.);
    d.press(Button::Left, 1, Mods::default());
    loaded.recv_timeout(Duration::from_secs(5)).unwrap();
    d.loaded();
    d.release(&mut pane, Instant::now());
    d.widths.drain().unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    assert_eq!(d.table.spans()[0].w, 400.);
}

#[test]
fn interleave_middle_press_unblocks_consumed_wake_without_redraw() {
    let root = Fixture::new("middle");
    for name in ["a", "b"] {
        fs::write(root.0.join(name), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let mut gate = crate::app::ListingWake::default();
    let now = Instant::now();
    let press = |button| Event::Press {
        x: 600.,
        y: 130.,
        button,
        clicks: 1,
    };
    d.route_input(&mut pane, &press(Button::Left), Mods::default(), now);
    assert!(d.blocks_listing());
    pane.toggle_sort(Column::Name, now);
    assert!(gate.poll(&mut pane, d.blocks_listing(), now).is_none());
    let effect = d.route_input(&mut pane, &press(Button::Middle), Mods::default(), now);
    assert!(!d.blocks_listing());
    assert!(effect.reschedule);
    assert_eq!(gate.deadline(&pane, d.blocks_listing(), now), Some(now));
    finish(&mut d, &mut pane, &rx);
    assert_eq!(pane.row(0).unwrap().name, "b");
}

#[test]
fn interleave_queued_letter_then_down_navigates_from_match() {
    with_pending("letterdown", |d, pane, _| {
        let now = Instant::now();
        let plain = Mods::default();
        let down = Event::Key(key(KeyName::Down, plain));
        d.route_input(pane, &Event::Text("r".into()), plain, now);
        d.route_input(pane, &down, plain, now);
        drain(d, pane);
        assert_eq!(d.selection().single(), Some(1));
    });
}

#[test]
fn interleave_live_text_then_down_navigates_from_match() {
    let root = Fixture::new("ordinary");
    for name in ["aa", "bb", "cc"] {
        fs::write(root.0.join(name), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let now = Instant::now();
    let plain = Mods::default();
    d.route_input(&mut pane, &Event::Text("b".into()), plain, now);
    d.route_input(
        &mut pane,
        &Event::Key(key(KeyName::Down, plain)),
        plain,
        now,
    );
    drain(&mut d, &mut pane);
    assert_eq!(d.selection().single(), Some(2));
}

#[test]
fn page_review_empty_refresh_cancels_resize_and_scroll_capture() {
    for pointer in [(846., 97.), (1270., 120.)] {
        let root = Fixture::new("empty-capture");
        for i in 0..32 {
            fs::write(root.0.join(i.to_string()), []).unwrap();
        }
        let (mut pane, rx) = root.pane();
        let mut d = Details::new(Skin::look_a());
        finish(&mut d, &mut pane, &rx);
        d.pointer = pointer;
        d.press(Button::Left, 1, Mods::default());
        assert!(d.captured());
        for i in 0..32 {
            fs::remove_file(root.0.join(i.to_string())).unwrap();
        }
        pane.refresh_visible(Instant::now());
        let end = Instant::now() + Duration::from_secs(5);
        while pane.row_count() != 0 {
            assert!(Instant::now() < end);
            let update = pane.poll(Instant::now());
            if update.changed {
                d.update(&pane, update);
            }
            std::thread::yield_now();
        }
        assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
        assert!(!d.captured(), "page took over at {pointer:?}");
    }
}

#[test]
fn review_refresh_keeps_header_drag_and_type_prefix() {
    let root = Fixture::new("background");
    for s in ["aa", "ab", "b"] {
        fs::write(root.0.join(s), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.pointer = (846., 97.);
    d.press(Button::Left, 1, Mods::default());
    let now = Instant::now();
    pane.toggle_sort(Column::Name, now);
    finish(&mut d, &mut pane, &rx);
    assert_eq!(d.table.dragging(), Some(0));
    d.cancel();
    d.header_focus = None;
    d.jump("a", now);
    drain(&mut d, &mut pane);
    pane.toggle_sort(Column::Name, now);
    finish(&mut d, &mut pane, &rx);
    d.jump("b", now);
    drain(&mut d, &mut pane);
    assert_eq!(
        pane.row(d.selection().single().unwrap()).unwrap().name,
        "ab"
    );
}

#[test]
fn review_marquee_holds_refresh_until_commit_then_remaps_band() {
    let root = Fixture::new("bandmap");
    for name in ["a", "b", "c"] {
        fs::write(root.0.join(name), []).unwrap();
    }
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    let now = Instant::now();
    let mut gate = crate::app::ListingWake::default();
    d.pointer = (600., 130.);
    d.press(Button::Left, 1, Mods::default());
    d.input(
        &mut pane,
        &Event::PointerMove { x: 660., y: 155. },
        Mods::default(),
        now,
    );
    assert_eq!(d.selection().len(), 2);
    pane.toggle_sort(Column::Name, now);
    assert!(gate.poll(&mut pane, d.blocks_listing(), now).is_none());
    assert!(d.captured());
    d.release(&mut pane, now);
    assert_eq!(gate.deadline(&pane, d.blocks_listing(), now), Some(now));
    finish(&mut d, &mut pane, &rx);
    assert_eq!(d.selection().iter().collect::<Vec<_>>(), vec![1, 2]);
}

#[test]
fn review_interrupted_type_scan_restarts_then_finishes_before_another_refresh() {
    let mut jump = jump::Jump::default();
    jump.push("z", Instant::now());
    assert!(jump.step(100_000, None, |_| "no".into()).is_none());
    assert!(jump.pending());
    jump.refresh(100_000, Some(99_999));
    let mut result = None;
    let until = Instant::now() + Duration::from_secs(5);
    while jump.pending() {
        assert!(Instant::now() < until && jump.blocks_listing());
        result = jump.step(100_000, Some(99_999), |i| {
            if i == 92_000 {
                "zoom".into()
            } else {
                "no".into()
            }
        });
    }
    assert_eq!(result, Some(92_000));
    assert!(!jump.blocks_listing());
}

#[cfg(feature = "a11y")]
#[test]
fn review_rejects_unknown_accessibility_before_queue_and_scroll_does_not_focus() {
    use mdshared_ui::a11y::{
        self,
        accesskit::{Action, ActionRequest, TreeId},
    };
    with_pending("action", |d, pane, _| {
        let request = |target_node, action| {
            Event::Action(ActionRequest {
                target_node,
                action,
                target_tree: TreeId::ROOT,
                data: None,
            })
        };
        let now = Instant::now();
        assert!(!d.input(
            pane,
            &request(a11y::id("elsewhere"), Action::Focus),
            Mods::default(),
            now
        ));
        assert!(d.replay.is_empty());
        drain(d, pane);
        assert!(!d.input(
            pane,
            &request(a11y::id("Details.Size"), Action::ScrollIntoView),
            Mods::default(),
            now
        ));
        assert_eq!(d.header_focus, None);
    });
}

#[test]
fn a_click_on_an_edge_after_a_reset_changes_no_width() {
    let root = Fixture::new("resetclick");
    let (mut pane, rx) = root.pane();
    let mut d = Details::new(Skin::look_a());
    finish(&mut d, &mut pane, &rx);
    d.reset_widths();
    d.layout((1280., 800.), 0);
    let before = d.table.to_setting();
    d.pointer = (846., 97.);
    d.press(Button::Left, 1, Mods::default());
    d.release(&mut pane, Instant::now());
    assert_eq!(d.table.to_setting(), before);
    // Name still takes the room of a wider window.
    let name = d.table.spans()[0].w;
    d.layout((1480., 800.), 0);
    assert_eq!(d.table.spans()[0].w, name + 200.);
}

#[test]
fn reset_widths_returns_to_the_defaults_and_outlives_the_saved_file() {
    let root = Fixture::new("resetwidths");
    let path = root.0.join("test.ini");
    let saved = "[details]\n0=400\n1=219\n";
    for loaded_first in [true, false] {
        fs::write(&path, saved).unwrap();
        let mut d = Details::new(Skin::look_a());
        d.layout((1280., 800.), 0);
        let fresh = d.table.to_setting();
        let (tx, rx) = mpsc::channel();
        d.widths.start(path.clone(), move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if loaded_first {
            assert!(d.loaded());
            assert_ne!(d.table.to_setting(), fresh);
        }
        d.reset_widths();
        d.loaded();
        d.layout((1280., 800.), 0);
        assert_eq!(d.table.to_setting(), fresh);
        assert!(d.table.columns()[0].flex > 0.);
        d.widths.drain().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("400") && !text.contains("219"), "{text}");
    }
}
