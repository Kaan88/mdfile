use super::*;
use mdshared_text::Bitmap;
use mdshared_ui::{gfx::Gfx, keys::Mods, theme::LIGHT};

pub(crate) fn fixtures() -> Vec<Volume> {
    [
        ('C', "Windows", 128, 474),
        ('D', "Data", 612, 1800),
        ('E', "KINGSTON", 2, 50),
    ]
    .into_iter()
    .map(|(letter, name, free, total)| {
        let kind = if letter == 'E' {
            Kind::Removable
        } else {
            Kind::Fixed
        };
        let mut v = Volume::fast(format!("{letter}:\\").into(), kind);
        v.label = Some(name.into());
        let available = if letter == 'E' {
            (21u64 << 30) / 10
        } else {
            free << 30
        };
        v.space = Some(Space {
            total: total << 30,
            available,
            free: available,
        });
        v
    })
    .collect()
}

fn window() -> Rect {
    Rect::new(0.0, 0.0, 1280.0, 800.0)
}

#[test]
fn look_a_scales_and_themes() {
    use mdshared_ui::theme::DARK;
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for percent in [100, 125, 150] {
            let scale = percent as f32 / 100.;
            let mut image = Bitmap::new(1280 * percent / 100, 800 * percent / 100);
            let mut gfx = Gfx::new();
            let mut p = Painter::new(&mut image, &mut gfx, scale);
            let mut sidebar = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
            sidebar.layout(window());
            p.fill(window(), pal.page);
            sidebar.draw(&mut p, &pal, (-1., -1.), Some(Target::Known(Alias::Videos)));
            let pixel = |x: f32, y: f32| {
                let i = 4 * ((y * scale) as usize * image.width as usize + (x * scale) as usize);
                [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
            };
            assert_eq!(pixel(230., 200.), pal.pane);
            assert_eq!(pixel(240., 200.), pal.page);
            assert_eq!(pixel(100., 303.), pal.on);
            assert_eq!(pixel(75., 466.), pal.danger);
            if let Some(dir) = std::env::var_os("MDFILE_SIDEBAR_RENDERS") {
                image
                    .write_png(
                        &std::path::PathBuf::from(dir).join(format!("app-{theme}-{percent}.png")),
                    )
                    .unwrap();
            }
        }
    }
}

#[test]
fn takeover_cancels_heading_press_and_hidden_focus_returns_to_heading() {
    use mdshared_ui::host::{Button, Event};
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(window());
    s.input(&Event::Press {
        x: 50.,
        y: 100.,
        button: Button::Left,
        clicks: 1,
    });
    assert_eq!(s.input.focus, Some(Entry::Heading(0)));
    s.input(&Event::Key(KeyPress {
        name: Some(KeyName::Down),
        mods: Mods::default(),
        text: None,
        repeat: false,
    }));
    assert_eq!(s.input.focus, Some(Entry::Row { group: 0, row: 0 }));
    assert_eq!(
        s.input(&Event::Release {
            x: 50.,
            y: 100.,
            button: Button::Left
        })
        .1,
        None
    );
    assert!(!s.prefs.pinned_closed);
    s.invoke(Entry::Heading(0));
    assert_eq!(s.input.focus, Some(Entry::Heading(0)));
}

#[test]
fn owned_moves_stay_exclusive_and_geometry_changes_cancel_drag() {
    use mdshared_ui::host::{Button, Event};
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    let small = Rect {
        h: 420.,
        ..window()
    };
    s.layout(small);
    let down = |x, y| Event::Press {
        x,
        y,
        button: Button::Left,
        clicks: 1,
    };
    s.input(&down(40., 129.));
    for x in [400., 500.] {
        assert!(s.input(&Event::PointerMove { x, y: 350. }).0);
    }
    assert!(s.input(&Event::PointerLeave).0);
    assert!(
        s.input(&Event::Release {
            x: 500.,
            y: 350.,
            button: Button::Left
        })
        .0
    );
    for resize in [true, false] {
        s.layout(small);
        let (_, thumb) = s.sections.thumb(s.view).unwrap();
        s.input(&down(thumb.x + 1., thumb.cy()));
        assert!(s.captures_pointer());
        if resize {
            s.layout(Rect { h: 430., ..small });
        } else {
            s.set_drives(&fixtures()[1..]);
        }
        assert!(!s.captures_pointer());
    }
}

#[test]
fn unresolved_drives_never_inherit_keyboard_focus() {
    use mdshared_ui::host::Event;
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(window());
    for d in &mut s.drives {
        d.unresolved = true;
    }
    let key = |name, shift| {
        Event::Key(KeyPress {
            name: Some(name),
            mods: Mods {
                shift,
                ..Default::default()
            },
            text: None,
            repeat: false,
        })
    };
    s.input(&key(KeyName::Tab, true));
    for name in [KeyName::End, KeyName::Down, KeyName::PageDown] {
        assert_eq!(s.input.focus, Some(Entry::Heading(1)));
        s.input(&key(name, false));
    }
    assert_eq!(s.input.focus, Some(Entry::Heading(1)));
    s.set_drives(&fixtures());
    assert!(!matches!(
        s.input(&key(KeyName::Enter, false)).1,
        Some(Action::Open(_))
    ));
}

#[test]
fn mixed_drive_stops_skip_disabled_rows_and_retire_focus_before_confirmation() {
    use mdshared_ui::host::Event;
    let drives = fixtures();
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &drives);
    s.layout(window());
    let key = |name| {
        Event::Key(KeyPress {
            name: Some(name),
            mods: Mods::default(),
            text: None,
            repeat: false,
        })
    };
    s.replace_drives(&drives, |_| false, |c| c == 'D');
    s.input(&key(KeyName::Tab));
    for (name, row) in [(KeyName::End, 2), (KeyName::Up, 0), (KeyName::Down, 2)] {
        s.input(&key(name));
        assert_eq!(s.input.focus, Some(Entry::Row { group: 1, row }));
    }
    s.replace_drives(&drives, |_| false, |c| c == 'E');
    assert_eq!(s.input.focus, Some(Entry::Heading(1)));
    s.set_drives(&drives);
    assert!(matches!(
        s.input(&key(KeyName::Enter)).1,
        Some(Action::Changed(_))
    ));
}

#[test]
fn scrolling_a_cached_page_keeps_focus_off_disabled_rows() {
    use mdshared_ui::host::{Button, Event};
    let drives = fixtures();
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &[]);
    s.replace_drives(&drives, |_| false, |_| true);
    s.layout(Rect {
        h: 200.,
        ..window()
    });
    s.scroll_by(9999.);
    let (_, thumb) = s.sections.thumb(s.view).unwrap();
    s.input(&Event::Press {
        x: thumb.x + 1.,
        y: thumb.cy(),
        button: Button::Left,
        clicks: 1,
    });
    assert_eq!(s.input.focus, Some(Entry::Heading(1)));
    s.set_drives(&drives);
    assert_eq!(s.input.focus, Some(Entry::Heading(1)));
    assert!(!s.captures_pointer());
}

#[test]
fn cached_press_cannot_activate_after_same_drive_is_confirmed() {
    use mdshared_ui::host::{Button, Event};
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(window());
    s.drives[0].unresolved = true;
    let down = Event::Press {
        x: 40.,
        y: 360.,
        button: Button::Left,
        clicks: 1,
    };
    let up = Event::Release {
        x: 40.,
        y: 360.,
        button: Button::Left,
    };
    s.input(&down);
    let armed = s.captures_pointer();
    // Initial enumeration confirms the cached letter and kind without a topology event.
    s.set_drives(&fixtures());
    assert_eq!(s.input(&up).1, None);
    assert!(!armed);
    s.input(&down);
    assert_eq!(
        s.input(&up).1,
        Some(Action::Open(Target::Drive(s.drives[0].letter)))
    );
}

#[test]
fn held_drive_is_cancelled_on_topology_change_and_narrow_layout() {
    use mdshared_ui::host::{Button, Event};
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(window());
    s.drives[0].unresolved = true;
    assert_eq!(s.activate(40., 360.), None);
    s.drives[0].unresolved = false;
    let down = Event::Press {
        x: 40.,
        y: 360.,
        button: Button::Left,
        clicks: 1,
    };
    let release = Event::Release {
        x: 40.,
        y: 360.,
        button: Button::Left,
    };
    for resize in [true, false] {
        assert_eq!(
            s.layout(Rect {
                w: 700.,
                ..window()
            })
            .w,
            240.
        );
        s.input(&down);
        assert!(s.captures_pointer() && s.owns_event(&release));
        if resize {
            assert_eq!(
                s.layout(Rect {
                    w: 699.,
                    ..window()
                })
                .w,
                0.
            );
            s.layout(window());
        } else {
            s.input.clear_drives();
        }
        assert!(!s.captures_pointer());
        assert_eq!(s.input(&release).1, None);
    }
}

#[test]
fn mouse_requires_matching_release_and_keyboard_reveals_last_drive() {
    use mdshared_ui::host::{Button, Event};
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(Rect {
        h: 420.,
        ..window()
    });
    let down = Event::Press {
        x: 40.,
        y: 129.,
        button: Button::Left,
        clicks: 1,
    };
    let release = |y| Event::Release {
        x: 40.,
        y,
        button: Button::Left,
    };
    s.input(&down);
    assert_eq!(s.input(&release(158.)).1, None);
    s.input(&down);
    assert_eq!(
        s.input(&release(129.)).1,
        Some(Action::Open(Target::Known(Alias::Profile)))
    );
    let key = |name| {
        Event::Key(KeyPress {
            name: Some(name),
            mods: Mods::default(),
            text: None,
            repeat: false,
        })
    };
    s.input(&key(KeyName::Tab));
    s.input(&key(KeyName::End));
    assert!(s.sections.scroll > 0.);
    assert_eq!(
        s.input(&key(KeyName::Enter)).1,
        Some(Action::Open(Target::Drive('E')))
    );
}

#[cfg(feature = "a11y")]
#[test]
fn accessible_drive_ids_follow_letters_and_collapsed_children_are_inert() {
    use mdshared_ui::{
        a11y::{
            self,
            accesskit::{Action as A, ActionRequest, TreeId},
        },
        host::Event,
    };
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(window());
    let mut tree = a11y::Tree::new(a11y::id("root"));
    let request = |name, action| {
        Event::Action(ActionRequest {
            target_node: a11y::id(name),
            target_tree: TreeId::ROOT,
            action,
            data: None,
        })
    };
    s.set_drives(&fixtures()[1..]);
    let id = a11y::id("Sidebar.Drive.E");
    tree.begin();
    s.nodes(&mut tree, &mut vec![], Some(Target::Drive('E')));
    assert_eq!(tree.get_mut(id).unwrap().is_selected(), Some(true));
    let click = request("Sidebar.Drive.E", A::Click);
    for d in &mut s.drives {
        d.unresolved = true;
    }
    assert_eq!(
        s.input(&request("Sidebar.Drive.E", A::Focus)),
        (false, None)
    );
    assert_eq!(s.input(&click), (false, None));
    assert!(!s.has_focus());
    assert_eq!(
        s.input(&request("Sidebar.Drive.E", A::ScrollIntoView)),
        (true, None)
    );
    s.set_drives(&fixtures()[1..]);
    assert_eq!(
        s.input(&Event::Key(KeyPress {
            name: Some(KeyName::Enter),
            mods: Mods::default(),
            text: None,
            repeat: false,
        })),
        (false, None)
    );
    assert_eq!(
        s.input(&request("Sidebar.Drive.E", A::Expand)),
        (false, None)
    );
    assert!(!s.has_focus());
    assert_eq!(s.input(&click).1, Some(Action::Open(Target::Drive('E'))));
    s.input(&request("Sidebar.Section.1", A::Collapse));
    tree.begin();
    s.nodes(&mut tree, &mut vec![], None);
    assert!(tree.get_mut(id).is_none());
    assert_eq!(s.input(&click), (false, None));
}

#[test]
fn scrollbar_focus_follows_visible_page() {
    use mdshared_ui::host::{Button, Event};
    let mut side = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    side.layout(Rect {
        h: 240.,
        ..window()
    });
    side.scroll_by(9999.);
    let (_, thumb) = side.sections.thumb(side.view).unwrap();
    side.input(&Event::Press {
        x: thumb.x + 1.,
        y: thumb.cy(),
        button: Button::Left,
        clicks: 1,
    });
    let visible = |s: &Sidebar| {
        let i = s.sections.index(s.input.focus.unwrap()).unwrap();
        let r = s.rect(i);
        assert!(r.y >= s.view.y && r.bottom() <= s.view.bottom());
    };
    visible(&side);
    side.input(&Event::PointerMove {
        x: thumb.x + 1.,
        y: side.view.y,
    });
    visible(&side);
}

#[test]
fn overlay_scrollbar_owns_hits_over_both_heading_and_rows() {
    let mut sidebar = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    sidebar.layout(Rect {
        h: 420.,
        ..window()
    });
    let (track, thumb) = sidebar.sections.thumb(sidebar.view).unwrap();
    let x = track.x + 2.;
    for y in [100., 129.] {
        assert!(thumb.contains(x, y));
        assert_eq!(sidebar.activate(x, y), None);
    }
    assert_eq!(
        sidebar.activate(track.x - 1., 129.),
        Some(Action::Open(Target::Known(Alias::Profile)))
    );
    assert_eq!(sidebar.prefs, Preferences::default());
}

#[test]
fn long_live_label_cannot_hide_the_drive_letter() {
    let mut gfx = Gfx::new();
    let mut render = |letter| {
        let mut drive = Volume::fast(format!("{letter}:\\").into(), Kind::Fixed);
        drive.label = Some("W".repeat(100));
        let mut sidebar = Sidebar::new(Skin::look_a(), Preferences::default(), &[drive]);
        sidebar.layout(window());
        let mut image = Bitmap::new(1280, 800);
        let mut p = Painter::new(&mut image, &mut gfx, 1.);
        sidebar.draw(&mut p, &LIGHT, (-1., -1.), None);
        image
    };
    let e = render('E');
    let f = render('F');
    // If the entire title were elided the two rendered rows would be identical.
    assert!((352..369).any(|y| {
        let start = (1280 * y + 175) * 4;
        e.pixels[start..start + 200] != f.pixels[start..start + 200]
    }));
    for bad in [
        "name\u{061c}",
        "\u{200f}share",
        "a\u{202e}b",
        "x\u{2066}",
        "a\nb",
    ] {
        let mut v = Volume::fast(r"E:\".into(), Kind::Fixed);
        v.label = Some(bad.into());
        assert_eq!(Drive::new(&v).unwrap().label, "Local Disk");
    }
}

#[test]
#[cfg(feature = "measure-m1")]
fn measurement_counts_only_fully_painted_pins_on_each_draw() {
    let mut sidebar = Sidebar::new(Skin::look_a(), Preferences::default(), &[]);
    let mut image = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.);
    let clipped = Rect::new(0., 0., 1280., 305.);
    for (size, damage, hidden, pins) in [
        (window(), window(), false, 7),
        (window(), clipped, false, 6),
        (clipped, window(), false, 5),
        (Rect::new(0., 0., 699., 800.), window(), false, 0),
        (window(), window(), true, 0),
    ] {
        sidebar.restore_preferences(Preferences {
            hidden,
            ..Default::default()
        });
        sidebar.layout(size);
        sidebar.begin_measurement(damage);
        sidebar.draw(&mut p, &LIGHT, (-1., -1.), None);
        assert_eq!(sidebar.painted_pins(), pins);
    }
}

#[test]
fn look_a_sidebar_at_one_to_one() {
    let mut sidebar = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    let r = sidebar.layout(window());
    assert_eq!((r.x, r.y, r.w, r.h), (0.0, 84.0, 240.0, 690.0));
    let mut image = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.0);
    p.fill(window(), LIGHT.page);
    sidebar.draw(
        &mut p,
        &LIGHT,
        (-1.0, -1.0),
        Some(Target::Known(Alias::Videos)),
    );
    if let Some(path) = std::env::var_os("MDFILE_SIDEBAR_SPECIMEN") {
        image.write_png(std::path::Path::new(&path)).unwrap();
    }
    let pixel = |x: usize, y: usize| {
        let i = (1280 * y + x) * 4;
        [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
    };
    // Chrome's DOMRect values for 03-details.html?thumb=1&look=a&icons=own.
    assert_eq!(pixel(239, 84), LIGHT.line);
    assert_eq!(pixel(240, 84), LIGHT.page);
    assert_eq!(pixel(100, 773), LIGHT.pane);
    assert_eq!(pixel(100, 774), LIGHT.page);
    for y in [129, 158, 187, 216, 245, 274, 303, 361, 404, 447] {
        assert!((y - 8..y + 8).any(|dy| (18..34).any(|x| pixel(x, dy) != pixel(16, dy))));
        assert!((y - 8..y + 8).any(|dy| (42..100).any(|x| pixel(x, dy) != pixel(16, dy))));
    }
    assert_eq!(pixel(7, 303), LIGHT.accent);
    assert_eq!(pixel(150, 289), LIGHT.on);
    assert_eq!(pixel(150, 317), LIGHT.pane);
    for (y, color) in [
        (380, LIGHT.accent),
        (423, LIGHT.accent),
        (466, LIGHT.danger),
    ] {
        assert_eq!(pixel(48, y), color);
        assert_eq!(pixel(157, y), LIGHT.line);
        assert_eq!(pixel(161, y), LIGHT.pane);
        assert!((y - 9..y + 2).any(|dy| (168..225).any(|x| pixel(x, dy) != LIGHT.pane)));
    }
}

#[test]
fn margins_are_inert_and_collapsing_reflows_drives() {
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(window());
    for (x, y) in [
        (18., 114.),
        (18., 143.),
        (5., 151.),
        (233., 151.),
        (239., 99.),
        (18., 346.),
        (18., 389.),
    ] {
        assert_eq!(s.activate(x, y), None);
    }
    assert_eq!(
        s.activate(18., 115.),
        Some(Action::Open(Target::Known(Alias::Profile)))
    );
    assert_eq!(
        s.activate(18., 200.),
        Some(Action::Open(Target::Known(Alias::Downloads)))
    );
    assert_eq!(
        s.activate(18., 347.),
        Some(Action::Open(Target::Drive('C')))
    );
    let Some(Action::Changed(prefs)) = s.activate(221., 100.) else {
        panic!()
    };
    assert!(prefs.pinned_closed);
    let mut restored = Sidebar::new(Skin::look_a(), prefs, &fixtures());
    restored.layout(window());
    assert_eq!(
        restored.activate(42., 143.),
        Some(Action::Open(Target::Drive('C')))
    );
    restored.activate(42., 128.);
    restored.set_drives(&fixtures()[1..]);
    assert_eq!(restored.activate(42., 143.), None);
    restored.activate(42., 128.);
    assert_eq!(
        restored.activate(42., 143.),
        Some(Action::Open(Target::Drive('D')))
    );
}

#[test]
fn shortcut_and_narrow_window_have_independent_state() {
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &[]);
    let mut k = KeyPress {
        name: Some(KeyName::Char('b')),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
        text: None,
        repeat: false,
    };
    assert_eq!(
        s.layout(Rect {
            w: 699.,
            ..window()
        })
        .w,
        0.
    );
    assert_eq!(s.activate(42., 129.), None);
    assert_eq!(s.layout(window()).w, 240.);
    assert!(matches!(
        s.shortcut(&k),
        Some(Action::Changed(Preferences { hidden: true, .. }))
    ));
    k.repeat = true;
    assert_eq!(s.shortcut(&k), None);
    k.repeat = false;
    k.mods.shift = true;
    assert_eq!(s.shortcut(&k), None);
    assert_eq!(s.layout(window()).w, 0.);
    k.mods.shift = false;
    s.shortcut(&k);
    assert_eq!(s.layout(window()).w, 240.);
}

#[test]
fn small_view_scroll_survives_metadata_and_clamps_on_removal() {
    let mut s = Sidebar::new(Skin::look_a(), Preferences::default(), &fixtures());
    s.layout(Rect {
        h: 420.,
        ..window()
    });
    s.scroll_by(500.);
    s.set_drives(&fixtures());
    assert_eq!(
        s.activate(42., 380.),
        Some(Action::Open(Target::Drive('E')))
    );
    s.set_drives(&[]);
    assert_eq!(
        s.activate(42., 129.),
        Some(Action::Open(Target::Known(Alias::Profile)))
    );
}
