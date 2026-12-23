use super::*;
use mdshared_app::dirlist::Attributes;
use mdshared_text::{Bitmap, image::Image};
use mdshared_ui::{
    gfx::Gfx,
    theme::{DARK, LIGHT},
};
use std::{ffi::OsStr, path::PathBuf};

const PANE: Rect = Rect::new(240., 84., 1040., 690.);
const NAMES: [&str; 20] = [
    "Edited",
    "RAW",
    "IMG_2224.jpg",
    "IMG_2225.jpg",
    "IMG_2227.jpg",
    "IMG_2228.jpg",
    "IMG_2231.jpg",
    "IMG_2232.jpg",
    "IMG_2233.jpg",
    "IMG_2236.jpg",
    "IMG_2240.jpg",
    "IMG_2241.jpg",
    "balloons-sunrise.png",
    "Göreme panorama.jpg",
    "MVI_2245.mp4",
    "IMG_2246.CR3",
    "IMG_2247.heic",
    "itinerary.pdf",
    "notes.md",
    "map-kapadokya.png",
];

fn file(name: &str) -> CompactEntry<'_> {
    CompactEntry {
        name: OsStr::new(name),
        kind: Kind::File,
        size: 0,
        modified: None,
        created: None,
        attributes: Attributes {
            hidden: false,
            system: false,
            read_only: false,
            offline: false,
            placeholder: false,
            reparse: ReparseKind::None,
        },
    }
}

#[test]
fn gaps_short_row_and_navigation() {
    let mut layout = Layout::new(PANE, Size::Medium, 20, 0.);
    assert_eq!(layout.cell(6), Rect::new(974., 96., 112., 150.));
    assert_eq!(layout.hit(254., 96.), Some(0));
    for point in [
        (253., 96.),
        (366., 100.),
        (255., 246.),
        (1215., 98.),
        (740., 440.),
    ] {
        assert_eq!(layout.hit(point.0, point.1), None);
    }
    assert_eq!(layout.navigate(Some(7), Nav::Right), Some(8));
    assert_eq!(layout.navigate(Some(15), Nav::Down), Some(19));
    assert_eq!(layout.navigate(Some(19), Nav::Up), Some(11));
    let mut empty = Layout::new(PANE, Size::Small, 0, 1.);
    assert_eq!(empty.navigate(None, Nav::End), None);
    assert_eq!(empty.hit(256., 100.), None);
}

#[test]
fn exact_fit_scroll_and_reflow() {
    let mut layout = Layout::new(Rect::new(0., 0., 260., 332.), Size::Medium, 101, 0.);
    assert_eq!(layout.grid.columns(), 2);
    assert_eq!(layout.navigate(None, Nav::Home), Some(0));
    assert_eq!(layout.navigate(Some(0), Nav::PageDown), Some(4));
    assert_eq!(layout.cell(4).bottom(), 320.);
    assert_eq!(layout.hit(15., 13.), Some(2));
    layout.reveal(100);
    assert_eq!(layout.cell(100).bottom(), 320.);
    layout.reveal(40);
    layout.resize(PANE, Size::Large);
    assert_eq!(layout.cell(40).y, 12. + PANE.y);
    layout.resize(Rect::new(0., 0., 259., 332.), Size::Medium);
    assert_eq!(layout.grid.columns(), 1);
    assert_eq!(layout.hit(14., 12.), Some(40));
    let mut layout = Layout::new(PANE, Size::Medium, 101, 154.);
    layout.resize(Rect::new(0., 0., 260., 332.), Size::Medium);
    assert_eq!(layout.hit(14., 15.), None);
    assert_eq!(layout.hit(14., 16.), Some(8));
}

#[test]
fn consecutive_reflows_keep_the_original_anchor() {
    let mut layout = Layout::new(PANE, Size::Medium, 1000, 1580.);
    let seven = Rect::new(240., 84., 900., 690.);
    assert_eq!(layout.hit(255., 96.), Some(80));
    layout.resize(seven, Size::Medium);
    assert_eq!(layout.hit(255., 96.), Some(77));
    layout.resize(PANE, Size::Medium);
    assert_eq!(layout.hit(255., 96.), Some(80));
    layout.resize(seven, Size::Medium);
    layout.scroll_to(158. * 13.);
    layout.resize(PANE, Size::Medium);
    assert_eq!(layout.hit(255., 96.), Some(88));
    layout.navigate(Some(88), Nav::Home);
    layout.resize(seven, Size::Medium);
    assert_eq!(layout.hit(255., 96.), Some(0));
}

#[test]
fn huge_deep_scroll_hits_exact_pixels() {
    // One column, odd viewport origin beyond f32's consecutive integer range.
    let pane = Rect::new(0., 83., 236., 279.);
    let mut layout = Layout::new(pane, Size::Huge, 100_000, 80_000. * 254.);
    assert_eq!(layout.cell(80_000).y, 95.);
    assert_eq!(layout.hit(15., 95.), Some(80_000));
    assert_eq!(layout.hit(15., 340.), Some(80_000));
    assert_eq!(layout.hit(15., 341.), None);
    assert_eq!(layout.hit(15., 349.), Some(80_001));
    let mut bitmap = Bitmap::new(236, 362);
    let mut gfx = Gfx::new();
    let mut requests = Requests::default();
    layout.draw(
        &mut Painter::new(&mut bitmap, &mut gfx, 1.),
        &Style {
            skin: &Skin::look_a(),
            pal: &LIGHT,
            selected: &Selection::default(),
            hover: None,
            cut: None,
        },
        |_| Some(file("a.png")),
        &mut requests,
    );
    assert_eq!(requests.0, [80_000, 80_001]);
    layout.reveal(99_999);
    assert_eq!(layout.cell(99_999).bottom(), 350.);
    assert_eq!(layout.hit(15., 104.), Some(99_999));
    assert_eq!(layout.hit(15., 103.), None);
}

#[test]
fn short_pane_reveal_stays_at_row_top() {
    let mut layout = Layout::new(Rect::new(0., 0., 260., 124.), Size::Medium, 9, 0.);
    for i in [4, 8, 0] {
        layout.reveal(i);
        let y = layout.cell(i).y;
        layout.reveal(i);
        assert_eq!(layout.cell(i).y, y);
        assert_eq!(y, layout.area.y);
        assert_eq!(layout.hit(15., 13.), Some(i));
    }
}

#[test]
fn transparent_picture_preserves_cell_fill_inside_border() {
    struct Transparent(Picture);
    impl Thumbnails for Transparent {
        fn request(&mut self, _: usize, _: &CompactEntry<'_>, _: u32) -> Thumbnail<'_> {
            Thumbnail::Ready(&mut self.0)
        }
    }
    let mut thumbnails = Transparent(Picture::new(Image::new(2, 2, vec![0; 16]).unwrap()));
    let mut selected = Selection::default();
    selected.select_only(1);
    selected.move_to(2, true);
    let layout = Layout::new(Rect::new(0., 0., 380., 174.), Size::Medium, 3, 0.);
    let skin = Skin::look_a();
    let mut bitmap = Bitmap::new(380, 174);
    let mut gfx = Gfx::new();
    layout.draw(
        &mut Painter::new(&mut bitmap, &mut gfx, 1.),
        &Style {
            skin: &skin,
            pal: &LIGHT,
            selected: &selected,
            hover: Some(2),
            cut: None,
        },
        |_| Some(file("transparent.png")),
        &mut thumbnails,
    );
    let pixel = |x: usize| {
        let i = 4 * (68 * 380 + x);
        [bitmap.pixels[i + 2], bitmap.pixels[i + 1], bitmap.pixels[i]]
    };
    for (i, fill) in [LIGHT.page, LIGHT.on, skin.row_hover[0]]
        .into_iter()
        .enumerate()
    {
        let left = 22 + i * 120;
        assert_ne!(pixel(left - 1), fill);
        assert_eq!(pixel(left + 48), fill);
        assert_eq!(pixel(left), fill);
    }
}

#[test]
fn fits_both_orientations() {
    let slot = Rect::new(8., 8., 96., 96.);
    assert_eq!(fit(slot, (400, 300)), Rect::new(8., 20., 96., 72.));
    assert_eq!(fit(slot, (200, 300)), Rect::new(24., 8., 64., 96.));
}

#[derive(Default)]
struct Requests(Vec<usize>);

impl Thumbnails for Requests {
    fn request(&mut self, index: usize, _: &CompactEntry<'_>, _: u32) -> Thumbnail<'_> {
        self.0.push(index);
        Thumbnail::Icon
    }
}

#[test]
fn rejects_unsafe_entries_before_request() {
    let mut bitmap = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
    let mut requests = Requests::default();
    Layout::new(PANE, Size::Medium, 8, 0.).draw(
        &mut painter,
        &Style {
            skin: &Skin::look_a(),
            pal: &LIGHT,
            selected: &Selection::default(),
            hover: None,
            cut: None,
        },
        |i| {
            let mut e = file("a.jpg");
            match i {
                0 => e.attributes.offline = true,
                1 => e.attributes.placeholder = true,
                2 => e.attributes.reparse = ReparseKind::Link,
                3 => e.attributes.reparse = ReparseKind::DirectoryLink,
                4 => e.attributes.reparse = ReparseKind::Other,
                5 => e.kind = Kind::Other,
                6 => e.kind = Kind::Folder,
                _ => {}
            }
            Some(e)
        },
        &mut requests,
    );
    assert_eq!(requests.0, [7]);
}

#[test]
fn hundred_thousand_touches_only_intersecting_rows() {
    let mut bitmap = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
    let mut selection = Selection::default();
    selection.select_all(100_000);
    for size in [Size::Small, Size::Medium, Size::Large, Size::Huge] {
        let mut layout = Layout::new(PANE, size, 100_000, 123456.);
        for end in [false, true] {
            if end {
                layout.reveal(99_999);
            }
            let mut requests = Requests::default();
            let mut reads = 0;
            layout.draw(
                &mut painter,
                &Style {
                    skin: &Skin::look_a(),
                    pal: &LIGHT,
                    selected: &selection,
                    hover: None,
                    cut: None,
                },
                |i| {
                    reads += 1;
                    let cell = layout.cell(i);
                    assert!(cell.bottom() > layout.area.y && cell.y < layout.area.bottom());
                    Some(file("a.jpg"))
                },
                &mut requests,
            );
            assert!((1..=77).contains(&reads));
            assert_eq!(reads, requests.0.len());
            assert_eq!(requests.0.last() == Some(&99_999), end);
        }
    }
}

// Rasterise kit.js's synthetic sun and two ridgelines directly into RGBA.
// The portrait SVG uses xMidYMid slice; the resulting Picture is itself portrait.
fn scene(i: usize, pixels: u32) -> Picture {
    let colors: [u32; 4] = [
        [0x8fd0ff, 0x3a9a5c, 0x2c6e49, 0xfff3b0],
        [0xffb37a, 0x7a4b8c, 0x3b2a5c, 0xffe2a8],
        [0xbfe3ff, 0xe9eef2, 0x9fb3c8, 0xffffff],
        [0xffd9a0, 0xc96f3b, 0x7a3f1d, 0xfff1c9],
        [0x9ad1c6, 0x2f7a78, 0x1d4f55, 0xf4ffd9],
        [0xd7c7ff, 0x5b6fd6, 0x2c3a8c, 0xffffff],
    ][i % 6];
    let (w, h) = if i % 4 == 1 {
        (pixels * 2 / 3, pixels)
    } else {
        (pixels, pixels * 3 / 4)
    };
    let scale = h as f32 / 72.;
    let transform =
        zeno::Transform::scale(scale, scale).then_translate(w as f32 / 2. - 48. * scale, 0.);
    let mut rgba = (colors[0] << 8 | 255)
        .to_be_bytes()
        .repeat((w * h) as usize);
    let mut layer = |path: &str, color: u32| {
        let (coverage, _) = zeno::Mask::new(path)
            .size(w, h)
            .transform(Some(transform))
            .render();
        for (pixel, a) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
            let [r, g, b, _] = *pixel;
            pixel[..3].copy_from_slice(&mix(
                [r, g, b],
                mdshared_ui::gfx::rgb(color),
                a as f32 / 255.,
            ));
        }
    };
    let x = 18 + i * 23 % 60 - 7;
    let y = 16 + i * 7 % 10;
    layer(
        &format!("M{x} {y}a7 7 0 1 0 14 0a7 7 0 1 0-14 0z"),
        colors[3],
    );
    let a = 18 + i % 9;
    let b = 46 + i * 5 % 10;
    layer(
        &format!("M0 72V{b}l{a} -18 18 14 16-10 44 30v8z"),
        colors[1],
    );
    layer("M0 72V60l30-12 26 10 40-14v28z", colors[2]);
    Picture::new(Image::new(w, h, rgba).unwrap())
}

struct Scenes(Option<Picture>);

impl Thumbnails for Scenes {
    fn request(&mut self, i: usize, _: &CompactEntry<'_>, pixels: u32) -> Thumbnail<'_> {
        match i {
            2..=13 | 19 => Thumbnail::Ready(self.0.insert(scene(i, pixels))),
            15 => Thumbnail::Pending,
            _ => Thumbnail::Icon,
        }
    }
}

#[test]
fn look_a_mockup_04() {
    let layout = Layout::new(PANE, Size::Medium, NAMES.len(), 0.);
    let skin = Skin::look_a();
    let mut selected = Selection::default();
    selected.select_only(6);
    selected.move_to(7, true);
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for percent in [100, 125, 150] {
            let scale = percent as f32 / 100.;
            let mut image = Bitmap::new(1280 * percent / 100, 800 * percent / 100);
            let mut gfx = Gfx::new();
            let mut p = Painter::new(&mut image, &mut gfx, scale);
            layout.draw(
                &mut p,
                &Style {
                    skin: &skin,
                    pal: &pal,
                    selected: &selected,
                    hover: Some(9),
                    cut: None,
                },
                |i| {
                    let mut e = file(NAMES[i]);
                    if i < 2 {
                        e.kind = Kind::Folder;
                    }
                    Some(e)
                },
                &mut Scenes(None),
            );
            let pixel = |x: f32, y: f32| {
                let i = 4 * ((y * scale) as usize * image.width as usize + (x * scale) as usize);
                [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
            };
            assert_eq!(pixel(984., 104.), pal.on);
            assert_eq!(pixel(1104., 104.), pal.on);
            assert_eq!(pixel(384., 264.), skin.row_hover[usize::from(pal.dark)]);
            assert_eq!(pixel(1090., 104.), pal.page);
            let contrast = |i| {
                let cell = layout.cell(i);
                (24..88)
                    .flat_map(|y| (24..88).map(move |x| (x, y)))
                    .map(|(x, y)| {
                        let color = pixel(cell.x + x as f32, cell.y + y as f32);
                        color
                            .into_iter()
                            .zip(pal.page)
                            .map(|(a, b)| u32::from(a.abs_diff(b)))
                            .sum::<u32>()
                    })
                    .sum::<u32>()
            };
            let ratio = contrast(15) as f32 / contrast(16) as f32;
            assert!((0.40..0.50).contains(&ratio), "{ratio}");
            // balloons-sunrise.png wraps into a second line.
            assert!((740..840).any(|x| (381..395).any(|y| pixel(x as f32, y as f32) != pal.page)));
            if let Some(dir) = std::env::var_os("MDFILE_GRID_RENDERS") {
                image
                    .write_png(&PathBuf::from(dir).join(format!("grid-{theme}-{percent}.png")))
                    .unwrap();
            }
        }
    }
}
