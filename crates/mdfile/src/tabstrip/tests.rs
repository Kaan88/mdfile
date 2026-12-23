use super::*;
use mdfile_core::state::{TabDescriptor, WindowKey, WindowState};
use mdshared_text::Bitmap;
use mdshared_ui::{
    gfx::Gfx,
    theme::{DARK, LIGHT},
};

fn tabs(n: usize) -> Vec<Tab<'static>> {
    let mut win = WindowState::new(WindowKey(1));
    win.restore_tabs(vec![TabDescriptor::Home; n], 0, None);
    win.tabs()
        .iter()
        .map(|t| Tab {
            id: t.id(),
            label: "Home",
            icon: glyph::HOME,
        })
        .collect()
}

fn strip<'a>(tabs: &'a [Tab<'a>], width: f32) -> Strip<'a> {
    Input::default().layout(Skin::look_a(), width, tabs, tabs.last().unwrap().id)
}

fn click(s: &Strip, button: Button, at: (f32, f32)) -> Option<Command> {
    let mut input = Input::default();
    assert!(input.down(s, button, at));
    input.up(s, button, at)
}

#[test]
fn even_shrink_and_overflow_keep_active_and_caption() {
    let tabs = tabs(40);
    let s = strip(&tabs[..8], 1280.);
    assert!(s.cell > 90. && s.cell < 180.);
    assert!(s.cells().all(|(_, r)| r.tab.w == s.cell));
    assert!(s.overflow.is_none());
    let s = strip(&tabs, 640.);
    assert_eq!(s.cell, 36.);
    assert!(s.cells().all(|(_, r)| r.close.is_none()));
    assert_eq!(s.cells().last().unwrap().0.id, tabs[39].id);
    let b = s.overflow.unwrap();
    assert!(b.right() + chrome::DRAG_MIN <= s.skin.caption_rect(640., 2).x);
    assert_eq!(
        click(&s, Button::Left, (b.cx(), b.cy())),
        Some(Command::Overflow)
    );
    assert_eq!(s.all().len(), 40);
    assert_eq!(s.select(tabs[0].id), Some(Command::Activate(tabs[0].id)));
    assert_eq!(s.hit((b.x - 1., b.cy())), None);
    assert_eq!(s.hit((b.right() + 1., b.cy())), None);
    let tiny = strip(&tabs, 100.);
    assert!(tiny.cells().next().is_none() && tiny.plus.is_none() && tiny.overflow.is_none());
}

#[test]
fn activation_inside_view_does_not_scroll() {
    let tabs = tabs(40);
    let mut input = Input::default();
    let end = input.layout(Skin::look_a(), 640., &tabs, tabs[39].id);
    assert_eq!(end.first, 32);
    let next = input.layout(Skin::look_a(), 640., &tabs, tabs[32].id);
    assert_eq!(next.first, end.first);
    assert_eq!(next.hit((64., 23.)), Some(Target::Body(tabs[32].id)));
    for (active, first) in [(31, 31), (34, 31), (39, 32), (0, 0), (7, 0), (8, 1)] {
        assert_eq!(
            input
                .layout(Skin::look_a(), 640., &tabs, tabs[active].id)
                .first,
            first
        );
    }
}

#[test]
fn viewport_change_cancels_drag() {
    let tabs = tabs(40);
    let mut input = Input::default();
    for (width, i) in [(640., 0), (640., 32), (700., 39)] {
        let end = input.layout(Skin::look_a(), 640., &tabs, tabs[39].id);
        assert!(input.down(&end, Button::Left, (64., 23.)));
        input.motion((110., 23.));
        input.layout(Skin::look_a(), 640., &tabs, tabs[39].id);
        assert!(input.captured());
        let next = input.layout(Skin::look_a(), width, &tabs, tabs[i].id);
        assert!(!input.captured());
        assert_eq!(input.up(&next, Button::Left, (110., 23.)), None);
    }
}

#[test]
fn exact_floor_still_fits() {
    let tabs = tabs(10);
    let s = strip(&tabs, 650.);
    assert_eq!(s.cell, 36.);
    assert_eq!(s.visible, 10);
    assert!(s.overflow.is_none());
    assert!(strip(&tabs, 649.).overflow.is_some());
}

#[test]
fn hits_and_caption_gaps() {
    let tabs = tabs(5);
    let s = strip(&tabs, 1280.);
    for at in [
        (49., 39.),
        (100., 5.),
        (100., 40.),
        (951., 24.),
        (960., 7.),
        (960., 39.),
        (985., 23.),
        (1100., 23.),
        (1279., 23.),
    ] {
        assert_eq!(s.hit(at), None, "{at:?}");
    }
    let id = tabs[0].id;
    assert_eq!(click(&s, Button::Left, (960., 23.)), Some(Command::New));
    assert_eq!(
        click(&s, Button::Left, (60., 23.)),
        Some(Command::Activate(id))
    );
    assert_eq!(
        click(&s, Button::Left, (211., 23.)),
        Some(Command::Close(id))
    );
    assert_eq!(
        click(&s, Button::Middle, (60., 23.)),
        Some(Command::Close(id))
    );
    assert_eq!(
        click(&s, Button::Right, (211., 23.)),
        Some(Command::Context(id))
    );
    assert_eq!(s.action(id, Action::MoveToWindow, true), None);
    assert_eq!(s.action(id, Action::Reopen, false), None);
    assert_eq!(s.action(tabs[4].id, Action::CloseRight, true), None);
    assert_eq!(
        s.action(id, Action::CloseOthers, true),
        Some(Command::CloseOthers(id))
    );
}

#[test]
fn reorder_only_on_matching_release_and_cancel_is_final() {
    let tabs = tabs(3);
    let s = strip(&tabs, 1280.);
    let mut input = Input::default();
    let from = (100., 20.);
    let to = (391., 23.); // over a close button
    assert!(input.down(&s, Button::Left, from));
    input.motion(to);
    assert_eq!(input.up(&s, Button::Middle, to), None);
    assert_eq!(
        input.up(&s, Button::Left, to),
        Some(Command::Reorder {
            tab: tabs[0].id,
            over: tabs[1].id
        })
    );
    assert!(input.down(&s, Button::Left, from));
    input.motion(to);
    input.cancel();
    assert_eq!(input.up(&s, Button::Left, to), None);
    assert!(input.down(&s, Button::Left, from));
    assert_eq!(input.up(&s, Button::Left, (200., 120.)), None);
    assert!(input.down(&s, Button::Left, from));
    input.motion(to);
    assert_eq!(input.up(&s, Button::Left, from), None);
}

#[test]
fn stale_popup_and_capture_never_retarget_replacements() {
    let tabs = tabs(4);
    let before = strip(&tabs[..3], 1280.);
    let after = strip(&tabs[1..], 1280.);
    let id = tabs[0].id;
    assert_eq!(after.select(id), None);
    for action in MENU {
        assert_eq!(after.action(id, action, true), None);
    }
    let mut input = Input::default();
    for button in [Button::Left, Button::Right, Button::Middle] {
        assert!(input.down(&before, button, (100., 23.)));
        assert_eq!(input.up(&after, button, (100., 23.)), None);
    }
    assert!(input.down(&before, Button::Left, (300., 23.)));
    assert_eq!(input.up(&after, Button::Left, (450., 23.)), None);
}

#[test]
fn look_a_07() {
    let mut twenty = tabs(20);
    for (tab, label) in twenty.iter_mut().zip([
        "Documents",
        "Downloads",
        "mdfile",
        "crates",
        "docs",
        "ref",
        "target",
        "Pictures",
        "2026-10 Kapadokya",
        "Invoices",
        "Taxes 2025",
        "Scans",
        "Desktop",
        "Projects",
        "sprawl",
        "markdown-shared-rs",
        "mdview",
        "ISO",
        "Backup",
        "media",
    ]) {
        tab.label = label;
        tab.icon = glyph::FOLDER;
    }
    let mut tabs = tabs(5);
    for (tab, (label, icon)) in tabs.iter_mut().zip([
        ("Documents", glyph::FOLDER),
        ("mdfile", glyph::FOLDER),
        ("Kapadokya ∣ Photos", glyph::SPLIT),
        ("ext:iso size:>1gb", glyph::SEARCH),
        (r"media (\\nas)", glyph::FOLDER),
    ]) {
        tab.label = label;
        tab.icon = icon;
    }
    let s = Input::default().layout(Skin::look_a(), 1280., &tabs, tabs[1].id);
    assert_eq!(s.cell, 180.);
    for (i, (tab, rects)) in s.cells().enumerate() {
        let x = 50. + i as f32 * 180.;
        assert_eq!(rects.tab, Rect::new(x, 6., 180., 34.));
        assert_eq!(rects.close, Some(Rect::new(x + 151., 13., 20., 20.)));
        assert_eq!(s.hit((x + 161., 23.)), Some(Target::Close(tab.id)));
        assert_eq!(s.hit((x + 18.5, 23.)), Some(Target::Body(tab.id)));
    }
    assert_eq!(s.plus, Some(Rect::new(954., 8., 30., 30.)));
    let crowded = Input::default().layout(Skin::look_a(), 1280., &twenty, twenty[2].id);
    assert_eq!(crowded.cell, 49.);
    assert!(crowded.overflow.is_none());
    assert!(crowded.cells().all(|(_, b)| b.close.is_none()));
    assert_eq!(crowded.plus, Some(Rect::new(1034., 8., 30., 30.)));
    for (name, s, pointer) in [
        ("tabs", &s, (600., 23.)),
        ("tabs-adjacent", &s, (420., 23.)),
        ("tabs-twenty", &crowded, (-1., -1.)),
    ] {
        for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
            for percent in [100, 125, 150] {
                let scale = percent as f32 / 100.;
                let mut image = Bitmap::new(1280 * percent / 100, 800 * percent / 100);
                let mut gfx = Gfx::new();
                let mut p = Painter::new(&mut image, &mut gfx, scale);
                p.fill(s.skin.title_rect(1280.), pal.title);
                s.draw(&mut p, &pal, pointer, &Input::default());
                check_ink(&image, &pal, percent, name);
                if let Some(dir) = std::env::var_os("MDFILE_TAB_RENDERS") {
                    let file = format!("{name}-{theme}-{percent}.png");
                    image
                        .write_png(&std::path::PathBuf::from(dir).join(file))
                        .unwrap();
                }
            }
        }
    }
}

/// Half-open device-pixel bounds. The fixture checks real ink independently
/// of hit testing, including the full-contrast centers of the close strokes.
fn check_ink(image: &Bitmap, pal: &Palette, percent: u32, name: &str) {
    let scale = |x: u32| (x * percent + 50) / 100;
    let pixel = |x, y| {
        let i = 4 * (y * image.width + x) as usize;
        [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
    };
    let ink = |left, right, bg: [u8; 3], fg, threshold| {
        let mut bounds = [u32::MAX, u32::MAX, 0, 0];
        let mut solid = false;
        for y in scale(13)..scale(33) {
            for x in scale(left)..scale(right) {
                let c = pixel(x, y);
                solid |= c == fg;
                if c.into_iter()
                    .zip(bg)
                    .any(|(a, b)| a.abs_diff(b) > threshold)
                {
                    bounds = [
                        bounds[0].min(x),
                        bounds[1].min(y),
                        bounds[2].max(x + 1),
                        bounds[3].max(y + 1),
                    ];
                }
            }
        }
        assert!(solid, "{name} {percent}% missing {fg:?} at {left}..{right}");
        bounds
    };
    let i = ((percent - 100) / 25) as usize;
    if name == "tabs-twenty" {
        assert_eq!(
            ink(54, 95, pal.title, pal.muted, 16),
            [[68, 19, 81, 28], [86, 23, 101, 35], [103, 28, 121, 42]][i]
        );
        assert_eq!(pixel(scale(155), scale(20)), pal.bar);
        return;
    }
    assert_eq!(pixel(scale(200), scale(20)), pal.title);
    assert_eq!(pixel(scale(350), scale(20)), pal.bar);
    assert_eq!(
        ink(59, 78, pal.title, pal.muted, 16),
        [[62, 19, 75, 28], [79, 23, 94, 35], [94, 28, 112, 42]][i]
    );
    // Segoe label bounds from Chrome, allowing one pixel for text rounding.
    #[cfg(windows)]
    for (actual, expected) in [
        (
            ink(79, 196, pal.title, pal.muted, 16),
            [[81, 18, 144, 27], [102, 24, 180, 35], [122, 29, 216, 42]][i],
        ),
        (
            ink(259, 377, pal.bar, pal.text, 16),
            [[261, 16, 298, 27], [327, 22, 372, 35], [392, 27, 446, 42]][i],
        ),
    ] {
        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 1),
            "{name} {percent}% label {actual:?} vs {expected:?}"
        );
    }
    let close = [[388, 20, 394, 26], [485, 25, 492, 32], [582, 30, 591, 39]][i];
    assert_ne!(pal.text, pal.muted);
    assert_eq!(ink(380, 402, pal.bar, pal.text, 16), close);
    let adjacent = name == "tabs-adjacent";
    let dx = if adjacent { 180 } else { 360 };
    assert_eq!(pixel(scale(380 + dx), scale(13)), pal.hover);
    assert_eq!(
        ink(380 + dx, 402 + dx, pal.hover, pal.muted, 16),
        [
            close[0] + scale(dx),
            close[1],
            close[2] + scale(dx),
            close[3]
        ]
    );
    if adjacent {
        assert_eq!(
            ink(764, 777, pal.title, pal.line, 0),
            [[769, 15, 770, 31], [961, 19, 963, 39], [1154, 23, 1155, 47]][i]
        );
    } else {
        assert_eq!(pixel(scale(769), scale(23)), pal.title);
    }
}
