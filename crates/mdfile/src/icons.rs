//! Visible-row icons. Views ask again on repaint; M5 can substitute a Picture
//! keyed by extension or (exact path, modified time) when the helper replies.
//! Drawn icons share one key across all extensions in the same family.

use crate::skin::Skin;
use mdfile_core::listing::CompactEntry;
use mdshared_app::dirlist::Kind;
use mdshared_ui::{
    gfx::{Painter, Rect, Rgb, rgb},
    glyph,
    picture::Picture,
    theme::Palette,
};
use std::{cell::RefCell, collections::HashMap, ffi::OsStr, path::Path};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum Family {
    Folder,
    Blank,
    Document,
    Sheet,
    Slide,
    Pdf,
    Text,
    Code,
    Markdown,
    Image,
    Video,
    Audio,
    Archive,
    Program,
    App,
    Shortcut,
}

fn family(kind: Kind, name: &OsStr) -> Family {
    use Family::*;
    match kind {
        Kind::Folder => return Folder,
        Kind::Other => return Blank,
        Kind::File => {}
    }
    let Some(ext) = Path::new(name).extension().and_then(OsStr::to_str) else {
        return Blank;
    };
    let mut buf = [0; 8];
    let Some(lower) = buf.get_mut(..ext.len()) else {
        return Blank;
    };
    lower.copy_from_slice(ext.as_bytes());
    lower.make_ascii_lowercase();
    match &*lower {
        b"doc" | b"docx" | b"docm" | b"odt" | b"rtf" => Document,
        b"xls" | b"xlsx" | b"xlsm" | b"ods" | b"csv" | b"tsv" => Sheet,
        b"ppt" | b"pptx" | b"pptm" | b"odp" => Slide,
        b"pdf" => Pdf,
        b"txt" | b"log" | b"srt" => Text,
        b"rs" | b"toml" | b"json" | b"xml" | b"yaml" | b"yml" | b"html" | b"css" | b"js"
        | b"jsx" | b"ts" | b"tsx" | b"py" | b"c" | b"h" | b"cpp" | b"hpp" | b"cs" | b"go"
        | b"java" | b"ps1" | b"bat" | b"cmd" | b"sh" => Code,
        b"md" | b"markdown" | b"mdx" => Markdown,
        b"png" | b"jpg" | b"jpeg" | b"gif" | b"bmp" | b"webp" | b"svg" | b"tif" | b"tiff"
        | b"heic" | b"avif" | b"cr3" | b"raw" => Image,
        b"mp4" | b"mkv" | b"webm" | b"avi" | b"mov" | b"wmv" => Video,
        b"mp3" | b"flac" | b"ogg" | b"wav" | b"m4a" | b"aac" | b"opus" => Audio,
        b"zip" | b"7z" | b"rar" | b"tar" | b"gz" | b"xz" | b"bz2" | b"zst" => Archive,
        b"exe" | b"msi" | b"msix" | b"com" => Program,
        b"ico" | b"cur" => App,
        b"lnk" | b"url" => Shortcut,
        _ => Blank,
    }
}

pub(crate) struct Icon {
    family: Family,
    hidden: bool,
}

pub(crate) fn icon_for(entry: &CompactEntry<'_>) -> Icon {
    Icon {
        family: family(entry.kind, entry.name),
        hidden: entry.attributes.hidden,
    }
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    family: Family,
    size: u32,
    scale: u32,
    dark: bool,
    outline: Rgb,
    accent: Rgb,
}

const CACHE_LIMIT: usize = 64;

thread_local! {
    static DRAWN: RefCell<HashMap<Key, Picture>> = RefCell::default();
    #[cfg(test)]
    static RASTERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Icon {
    pub fn draw(self, p: &mut Painter, rect: Rect, pal: &Palette, skin: &Skin) {
        let key = Key {
            family: self.family,
            size: rect.w.to_bits(),
            scale: p.scale.to_bits(),
            dark: pal.dark,
            outline: pal.muted,
            accent: if self.family == Family::Shortcut {
                pal.accent
            } else if pal.dark {
                skin.folder_dark
            } else {
                skin.folder_light
            },
        };
        let side = (rect.w * p.scale).round().clamp(1., 256.) as u32;
        DRAWN.with_borrow_mut(|cache| {
            // Bound retained sizes across DPI and theme changes.
            if cache.len() >= CACHE_LIMIT && !cache.contains_key(&key) {
                cache.clear();
            }
            cache
                .entry(key)
                .or_insert_with_key(|k| raster(k, side))
                .draw(p, rect, 0., if self.hidden { 0.45 } else { 1. });
        });
    }
}

// kit.js OWN, on its 16-unit grid. Use the toolkit's rasterizer (zeno)
// directly to retain transparent pixels across hover and selection changes.
fn raster(key: &Key, side: u32) -> Picture {
    use Family::*;
    #[cfg(test)]
    RASTERS.set(RASTERS.get() + 1);
    let mut rgba = vec![0u8; (4 * side * side) as usize];
    let scale = side as f32 / glyph::GRID;
    let mut layer = |path: &str, width: f32, color: Rgb| {
        let mut mask = zeno::Mask::new(path);
        if width > 0. {
            let mut stroke = zeno::Stroke::new(width);
            stroke.cap(zeno::Cap::Round).join(zeno::Join::Round);
            mask.style(stroke);
        }
        let (coverage, _) = mask
            .size(side, side)
            .transform(Some(zeno::Transform::scale(scale, scale)))
            .render();
        for (dst, a) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
            if a == 0 {
                continue;
            }
            // Source over, stored as straight RGBA for Picture.
            let src = u32::from(a) * 255;
            let keep = u32::from(dst[3]) * u32::from(255 - a);
            let total = src + keep;
            for (d, c) in dst.iter_mut().zip(color) {
                *d = ((src * u32::from(c) + keep * u32::from(*d) + total / 2) / total) as u8;
            }
            dst[3] = ((total + 127) / 255) as u8;
        }
    };
    let tone = |light, dark| rgb(if key.dark { dark } else { light });
    if key.family != Folder {
        layer(glyph::DOC, 1.1, key.outline);
    }
    let doc = tone(0x2f6fd0, 0x6aa9ff);
    let app = tone(0x5a6a80, 0x9fb0c8);
    const WINDOW: &str = "M5.9 8h4.2a.6 .6 0 0 1 .6 .6v2.8a.6 .6 0 0 1-.6 .6H5.9a.6 .6 0 0 1-.6-.6V8.6a.6 .6 0 0 1 .6-.6z";
    match key.family {
        Folder => layer(glyph::FOLDER, 0., key.accent),
        Blank => {}
        Document | Text => layer(
            "M5.6 8h4.8M5.6 10h4.8M5.6 12h3",
            1.1,
            if key.family == Document {
                doc
            } else {
                tone(0x7b7f87, 0xa3a3a3)
            },
        ),
        Sheet => layer(
            "M5.5 7.8h5v4.4h-5zM5.5 10h5M8 7.8v4.4",
            0.9,
            tone(0x1f8f4e, 0x5fcf8c),
        ),
        Slide => layer(
            "M6 8h4a.7 .7 0 0 1 .7 .7v2.4a.7 .7 0 0 1-.7 .7H6a.7 .7 0 0 1-.7-.7V8.7a.7 .7 0 0 1 .7-.7z",
            0.,
            tone(0xd9642b, 0xff9a5c),
        ),
        Pdf => layer(
            "M6 9h4a.7 .7 0 0 1 .7 .7v1.6a.7 .7 0 0 1-.7 .7H6a.7 .7 0 0 1-.7-.7V9.7a.7 .7 0 0 1 .7-.7z",
            0.,
            tone(0xd0382b, 0xff7b70),
        ),
        Code => layer(
            "M7 8.2L5.4 10 7 11.8M9 8.2l1.6 1.8L9 11.8",
            1.2,
            tone(0x16898f, 0x5fd0d6),
        ),
        Markdown => layer(
            "M5.3 12V8.3l1.3 1.5 1.3-1.5V12M10.3 8.3v3.3M9.3 10.7l1 1 1-1",
            1.,
            doc,
        ),
        Image => layer(
            "M5 12.3l2-2.7 1.4 1.5 1-1 1.6 2.2zM9.1 7.9a.8 .8 0 1 0 1.6 0a.8 .8 0 1 0-1.6 0z",
            0.,
            tone(0x2f9e62, 0x58c98a),
        ),
        Video => layer("M6.3 7.6l4.2 2.4-4.2 2.4z", 0., tone(0x8a5cd6, 0xb08df0)),
        Audio => {
            let pink = tone(0xd6589a, 0xf08ac0);
            layer(
                "M5.6 11.2a1.4 1.4 0 1 0 2.8 0a1.4 1.4 0 1 0-2.8 0z",
                0.,
                pink,
            );
            layer("M8.4 11.2V7.4l2.1-.5", 1.1, pink);
        }
        Archive => layer("M8 6.5v1M8 8.5v1M8 10.5v1.5", 1.6, key.accent),
        // Before M5 there is no embedded artwork. Use the original OWN
        // fallbacks before kit.js substitutes example embedded icons.
        Program => {
            layer(WINDOW, 1., app);
            layer("M5.3 8h5.4v1.4H5.3z", 0., app);
        }
        App => layer(WINDOW, 0., app),
        Shortcut => layer(
            "M5.5 12.3c0-2 1.2-3.3 3.2-3.3M7.5 7.5L9 9l-1.5 1.5",
            1.2,
            key.accent,
        ),
    }
    Picture::new(mdshared_text::image::Image::new(side, side, rgba).expect("square RGBA icon"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_opacity_and_family_colors_follow_theme_over_selection() {
        use mdshared_ui::{
            gfx::Gfx,
            theme::{DARK, LIGHT},
        };
        let mut gfx = Gfx::new();
        for (pal, gold, red) in [
            (LIGHT, rgb(0xc8901a), rgb(0xd0382b)),
            (DARK, rgb(0xdcab3f), rgb(0xff7b70)),
        ] {
            let mut sample = |family, hidden| {
                let mut bmp = mdshared_text::Bitmap::new(32, 32);
                let mut p = Painter::new(&mut bmp, &mut gfx, 2.);
                let rect = Rect::new(0., 0., 16., 16.);
                p.fill(rect, pal.on);
                Icon { family, hidden }.draw(&mut p, rect, &pal, &Skin::look_a());
                let pixel = |x: usize, y: usize| {
                    let i = 4 * (y * 32 + x);
                    [bmp.pixels[i + 2], bmp.pixels[i + 1], bmp.pixels[i]]
                };
                if family == Family::Folder {
                    assert_ne!(pixel(7, 7), pal.on); // tab
                    assert_eq!(pixel(22, 7), pal.on);
                }
                pixel(16, 20)
            };
            assert_eq!(sample(Family::Folder, false), gold);
            assert_eq!(sample(Family::Pdf, false), red);
            let faded = sample(Family::Folder, true);
            for i in 0..3 {
                let expected = 0.45 * gold[i] as f32 + 0.55 * pal.on[i] as f32;
                assert!((faded[i] as f32 - expected).abs() <= 1.);
            }
        }
    }

    #[test]
    fn repeated_draws_share_pixels_and_dpi_changes_are_bounded() {
        use mdshared_ui::{gfx::Gfx, theme::LIGHT};
        DRAWN.with_borrow_mut(HashMap::clear);
        RASTERS.set(0);
        let mut gfx = Gfx::new();
        let mut bmp = mdshared_text::Bitmap::new(64, 64);
        let mut draw = |scale, hidden| {
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            Icon {
                family: Family::Folder,
                hidden,
            }
            .draw(&mut p, Rect::new(0., 0., 16., 16.), &LIGHT, &Skin::look_a());
        };
        for i in 0..=CACHE_LIMIT {
            let scale = 1. + i as f32 / 32.;
            draw(scale, false);
            draw(scale, true);
            assert_eq!(RASTERS.get(), i + 1);
            assert!(DRAWN.with_borrow(HashMap::len) <= CACHE_LIMIT);
        }
    }

    #[test]
    fn family_marks_are_distinct_and_leave_the_page_outline_intact() {
        use Family::*;
        use mdshared_ui::{
            gfx::Gfx,
            theme::{DARK, LIGHT},
        };
        let mut gfx = Gfx::new();
        for pal in [LIGHT, DARK] {
            for side in [16, 20, 24] {
                let mut seen = std::collections::HashSet::new();
                let mut outline = None;
                for family in [
                    Blank, Document, Sheet, Slide, Pdf, Text, Code, Markdown, Image, Video, Audio,
                    Archive, Program, App, Shortcut,
                ] {
                    let mut bmp = mdshared_text::Bitmap::new(side, side);
                    let mut p = Painter::new(&mut bmp, &mut gfx, side as f32 / 16.);
                    let rect = Rect::new(0., 0., 16., 16.);
                    p.fill(rect, pal.page);
                    Icon {
                        family,
                        hidden: false,
                    }
                    .draw(&mut p, rect, &pal, &Skin::look_a());
                    let top = &bmp.pixels[..side as usize * 4 * 5];
                    assert_eq!(outline.get_or_insert_with(|| top.to_vec()), top);
                    assert!(seen.insert(bmp.pixels), "{family:?} at {side}px");
                }
            }
        }
    }

    #[test]
    fn classification_uses_last_extension_of_files_only() {
        use Family::*;
        assert_eq!(family(Kind::Folder, "folder.exe".as_ref()), Folder);
        assert_eq!(family(Kind::Other, "file.md".as_ref()), Blank);
        for (name, expected) in [
            (".gitignore", Blank),
            ("Cargo.lock", Blank),
            ("LICENSE", Blank),
            ("notes.MarkDown", Markdown),
            ("build.RS", Code),
            ("Cargo.toml", Code),
            ("report.docx", Document),
            ("data.csv", Sheet),
            ("talk.pptx", Slide),
            ("memo.pdf", Pdf),
            ("notes.txt", Text),
            ("İ.png", Image),
            ("clip.mp4", Video),
            ("song.m4a", Audio),
            ("a.tar.gz", Archive),
            ("setup.msi", Program),
            ("mdfile.ICO", App),
            ("mdfile.exe - Shortcut.lnk", Shortcut),
        ] {
            assert_eq!(family(Kind::File, name.as_ref()), expected, "{name}");
        }
    }
}
