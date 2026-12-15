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
    Strip::new(Skin::look_a(), width, tabs, tabs.last().unwrap().id)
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
    let s = Strip::new(Skin::look_a(), 1280., &tabs, tabs[1].id);
    assert_eq!(s.cell, 180.);
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for percent in [100, 125, 150] {
            let scale = percent as f32 / 100.;
            let mut image = Bitmap::new(1280 * percent / 100, 800 * percent / 100);
            let mut gfx = Gfx::new();
            let mut p = Painter::new(&mut image, &mut gfx, scale);
            p.fill(s.skin.title_rect(1280.), pal.title);
            s.draw(&mut p, &pal, (600., 23.), &Input::default());
            for (x, color) in [(200, pal.title), (350, pal.bar), (730, pal.hover)] {
                let i = 4 * ((20 * percent / 100) * image.width + x * percent / 100) as usize;
                assert_eq!(
                    [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]],
                    color
                );
            }
            if let Some(dir) = std::env::var_os("MDFILE_TAB_RENDERS") {
                let file = format!("tabs-{theme}-{percent}.png");
                image
                    .write_png(&std::path::PathBuf::from(dir).join(file))
                    .unwrap();
            }
        }
    }
}
