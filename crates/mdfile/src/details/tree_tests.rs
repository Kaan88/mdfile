use super::*;
use mdfile_core::{
    listing::Sort,
    treelist::{Branch, ListingSource, Projection, Row, Status},
};
use mdshared_app::dirlist::{Attributes, CompactEntry, Kind, ReparseKind};
use mdshared_text::Bitmap;
use mdshared_ui::{
    gfx::{Face, Gfx, Painter, Rgb, rgb},
    theme::{DARK, LIGHT, Palette},
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct TreeItem {
    name: OsString,
    kind: Kind,
    size: u64,
    modified: Option<SystemTime>,
    hidden: bool,
}

impl TreeItem {
    fn folder(name: &str, modified: Option<SystemTime>) -> Self {
        Self {
            name: OsString::from(name),
            kind: Kind::Folder,
            size: 0,
            modified,
            hidden: false,
        }
    }

    fn file(name: &str, size_kb: u64, modified: Option<SystemTime>) -> Self {
        Self {
            name: OsString::from(name),
            kind: Kind::File,
            size: size_kb * 1024,
            modified,
            hidden: false,
        }
    }

    fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    fn as_compact(&self) -> CompactEntry<'_> {
        CompactEntry {
            name: self.name.as_os_str(),
            kind: self.kind,
            size: self.size,
            modified: self.modified,
            created: None,
            attributes: Attributes {
                hidden: self.hidden,
                system: false,
                read_only: false,
                offline: false,
                placeholder: false,
                reparse: ReparseKind::None,
            },
        }
    }
}

struct TreeFolder {
    directory: PathBuf,
    items: Vec<TreeItem>,
}

impl TreeFolder {
    fn new(directory: PathBuf, items: Vec<TreeItem>) -> Self {
        Self { directory, items }
    }
}

impl ListingSource for TreeFolder {
    fn row_count(&self) -> usize {
        self.items.len()
    }

    fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        self.items.get(row).map(TreeItem::as_compact)
    }

    fn row_of(&self, path: &Path) -> Option<usize> {
        if path.parent() != Some(self.directory.as_path()) {
            return None;
        }
        let name = path.file_name()?;
        self.items.iter().position(|item| item.name == name)
    }
}

fn sample_time(offset_secs: u64) -> Option<SystemTime> {
    // 2026-12-10 UTC; compared via timestamp mask against mockup 06.
    Some(UNIX_EPOCH + Duration::from_secs(1_796_920_000 + offset_secs))
}

struct Mockup06 {
    root: PathBuf,
    crates_dir: PathBuf,
    mdfile_core_dir: PathBuf,
    docs_dir: PathBuf,
    ref_dir: PathBuf,
    root_listing: TreeFolder,
    crates_listing: TreeFolder,
    mdfile_core_listing: TreeFolder,
    docs_listing: TreeFolder,
}

impl Mockup06 {
    fn new() -> Self {
        let root = PathBuf::from("mdfile");
        let crates_dir = root.join("crates");
        let mdfile_core_dir = crates_dir.join("mdfile-core");
        let docs_dir = root.join("docs");
        let ref_dir = root.join("ref");
        let t = sample_time;
        let root_listing = TreeFolder::new(
            root.clone(),
            vec![
                TreeItem::folder(".git", t(0)),
                TreeItem::folder(".github", t(60)),
                TreeItem::folder("crates", t(120)),
                TreeItem::folder("docs", t(180)),
                TreeItem::folder("ref", t(240)),
                TreeItem::folder("target", t(300)),
                TreeItem::folder("tests", t(360)),
                TreeItem::file(".gitignore", 1, t(420)),
                TreeItem::file("AGENTS.md", 19, t(480)),
                TreeItem::file("build.rs", 2, t(540)),
                TreeItem::file("Cargo.lock", 151, t(600)),
                TreeItem::file("Cargo.toml", 2, t(660)),
            ],
        );
        let crates_listing = TreeFolder::new(
            crates_dir.clone(),
            vec![
                TreeItem::folder("mdfile", t(720)),
                TreeItem::folder("mdfile-core", t(780)),
                TreeItem::folder("mdfile-shell", t(840)),
            ],
        );
        let mdfile_core_listing = TreeFolder::new(
            mdfile_core_dir.clone(),
            vec![
                TreeItem::folder("src", t(900)),
                TreeItem::file("Cargo.toml", 1, t(960)),
            ],
        );
        let docs_listing = TreeFolder::new(
            docs_dir.clone(),
            vec![
                TreeItem::folder("mockups", t(1020)),
                TreeItem::folder("research", t(1080)),
                TreeItem::file("BRIEF.md", 5, t(1140)),
                TreeItem::file("PLAN.md", 61, t(1200)),
                TreeItem::file("SYNTH-PROMPT.md", 5, t(1260)),
            ],
        );
        Self {
            root,
            crates_dir,
            mdfile_core_dir,
            docs_dir,
            ref_dir,
            root_listing,
            crates_listing,
            mdfile_core_listing,
            docs_listing,
        }
    }

    fn projection(&self) -> Projection<'_> {
        Projection::new(
            &self.root,
            &self.root_listing,
            [
                (
                    self.crates_dir.as_path(),
                    Branch::Listed(&self.crates_listing),
                ),
                (
                    self.mdfile_core_dir.as_path(),
                    Branch::Listed(&self.mdfile_core_listing),
                ),
                (self.docs_dir.as_path(), Branch::Listed(&self.docs_listing)),
                (self.ref_dir.as_path(), Branch::Loading),
            ],
        )
    }
}

fn pixel(image: &Bitmap, x: usize, y: usize) -> Rgb {
    let i = (image.width as usize * y + x) * 4;
    [image.pixels[i + 2], image.pixels[i + 1], image.pixels[i]]
}

fn dev(v: f32, scale: f32) -> usize {
    (v * scale).round() as usize
}

fn ink_bounds(
    image: &Bitmap,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    bg: Rgb,
) -> Option<(usize, usize, usize, usize)> {
    let (mut min_x, mut min_y) = (usize::MAX, usize::MAX);
    let (mut max_x, mut max_y) = (0, 0);
    let mut found = false;
    for y in y0..y1 {
        for x in x0..x1 {
            if pixel(image, x, y) != bg {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    found.then_some((min_x, min_y, max_x, max_y))
}

fn region_contrast(image: &Bitmap, x0: usize, y0: usize, x1: usize, y1: usize, bg: Rgb) -> u64 {
    let mut sum = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = pixel(image, x, y);
            sum += u64::from(c[0].abs_diff(bg[0]))
                + u64::from(c[1].abs_diff(bg[1]))
                + u64::from(c[2].abs_diff(bg[2]));
        }
    }
    sum
}

fn has_warm_ink(image: &Bitmap, x0: usize, y0: usize, x1: usize, y1: usize) -> bool {
    for y in y0..y1 {
        for x in x0..x1 {
            let [r, _g, b] = pixel(image, x, y);
            if r > b.saturating_add(30) {
                return true;
            }
        }
    }
    false
}

fn paint_frame(
    d: &mut Details,
    projection: &Projection<'_>,
    pal: &Palette,
    percent: u32,
    sort: Option<Sort>,
    focus: bool,
) -> Bitmap {
    let scale = percent as f32 / 100.;
    let mut image = Bitmap::new(1280 * percent / 100, 800 * percent / 100);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, scale);
    p.fill(Rect::new(0., 0., 1280., 800.), pal.page);
    d.paint_tree(&mut p, pal, projection, sort, focus);
    image
}

#[test]
fn look_a_mockup_06_geometry_and_ink() {
    let fixture = Mockup06::new();
    let projection = fixture.projection();
    assert_eq!(projection.len(), 23);
    assert_eq!(projection.entry_count(), 22);
    assert_eq!(projection.expanded_count(), 4);
    assert!(matches!(
        projection.row(15),
        Some(Row::Status {
            depth: 1,
            status: Status::Loading,
            ..
        })
    ));

    let skin = Skin::look_a();
    let mut d = Details::new(skin);
    d.layout((1280., 800.), projection.len());
    // Mockup 06: PLAN.md (row 12) selected via pointer, mdfile-core (row 4) hovered.
    d.selected.edit().select_only(12);
    d.keyboard = false;
    d.pointer = (500., 116. + 4. * 28. + 14.);
    let sort = Some(Sort {
        column: Column::Name,
        descending: false,
    });

    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for percent in [100u32, 125, 150] {
            let scale = percent as f32 / 100.;
            let image = paint_frame(&mut d, &projection, &pal, percent, sort, false);

            if let Some(dir) = std::env::var_os("MDFILE_TREE_RENDERS") {
                let dir = PathBuf::from(dir);
                let _ = std::fs::create_dir_all(&dir);
                image
                    .write_png(&dir.join(format!("tree-{theme}-{percent}.png")))
                    .unwrap();
            }

            // Header rule and all three Look A column dividers.
            assert_eq!(
                pixel(&image, dev(240., scale), dev(114., scale) - 1),
                pal.line
            );
            assert_eq!(
                pixel(&image, dev(239., scale), dev(114., scale) - 1),
                pal.page
            );
            for col_x in [846., 996., 1186.] {
                assert_eq!(
                    pixel(&image, dev(col_x, scale), dev(98., scale)),
                    pal.line,
                    "column divider at x={col_x} ({theme} {percent}%)"
                );
            }

            // Hovered row 4 (mdfile-core, y=228..256) and selected row 12 (PLAN.md, y=452..480).
            let hover_fill = skin.row_hover[usize::from(pal.dark)];
            assert_eq!(
                pixel(&image, dev(500., scale), dev(228., scale)),
                hover_fill
            );
            assert_eq!(
                pixel(&image, dev(244., scale), dev(242., scale)),
                hover_fill
            );
            assert_eq!(
                pixel(&image, dev(500., scale), dev(228., scale) - 1),
                pal.page
            );

            assert_eq!(pixel(&image, dev(500., scale), dev(452., scale)), pal.on);
            assert_eq!(pixel(&image, dev(244., scale), dev(466., scale)), pal.on);
            assert_eq!(pixel(&image, dev(1275., scale), dev(466., scale)), pal.on);
            assert_eq!(
                pixel(&image, dev(244., scale) - 1, dev(466., scale)),
                pal.page
            );
            assert_eq!(pixel(&image, dev(1276., scale), dev(466., scale)), pal.page);

            if percent == 100 && !pal.dark {
                assert_eq!(pixel(&image, 500, 452), rgb(0xdce7f6));
                assert_eq!(pixel(&image, 500, 228), rgb(0xececec));
            }

            // Disclosure orientation: collapsed .git (row 0, RIGHT) vs expanded crates (row 2, DOWN).
            let collapsed = ink_bounds(
                &image,
                dev(252., scale),
                dev(116. + 6., scale),
                dev(264., scale),
                dev(116. + 22., scale),
                pal.page,
            )
            .expect("collapsed chevron ink");
            assert!(
                collapsed.3 - collapsed.1 > collapsed.2 - collapsed.0,
                "collapsed chevron should be taller than wide ({theme} {percent}%): {collapsed:?}"
            );

            let expanded = ink_bounds(
                &image,
                dev(252., scale),
                dev(116. + 2. * 28. + 6., scale),
                dev(264., scale),
                dev(116. + 2. * 28. + 22., scale),
                pal.page,
            )
            .expect("expanded chevron ink");
            assert!(
                expanded.2 - expanded.0 > expanded.3 - expanded.1,
                "expanded chevron should be wider than tall ({theme} {percent}%): {expanded:?}"
            );

            // 16 logical px indent per level for both chevrons and folder icons:
            // row 2 crates (d=0), row 3 mdfile (d=1), row 5 src (d=2).
            let step = (16. * scale).round() as isize;
            let mut chev_x = [0usize; 3];
            let mut icon_x = [0usize; 3];
            for (depth, row_idx) in [(0usize, 2usize), (1, 3), (2, 5)] {
                let y = 116. + row_idx as f32 * 28.;
                let cx = 252. + depth as f32 * 16.;
                let ix = 270. + depth as f32 * 16.;
                if depth > 0 {
                    assert_eq!(
                        ink_bounds(
                            &image,
                            dev(245., scale),
                            dev(y + 4., scale),
                            dev(cx - 1., scale),
                            dev(y + 24., scale),
                            pal.page,
                        ),
                        None,
                        "indent margin before depth {depth} should be blank ({theme} {percent}%)"
                    );
                }
                chev_x[depth] = ink_bounds(
                    &image,
                    dev(cx, scale),
                    dev(y + 6., scale),
                    dev(cx + 12., scale),
                    dev(y + 22., scale),
                    pal.page,
                )
                .expect("chevron ink")
                .0;
                icon_x[depth] = ink_bounds(
                    &image,
                    dev(ix, scale),
                    dev(y + 6., scale),
                    dev(ix + 16., scale),
                    dev(y + 22., scale),
                    pal.page,
                )
                .expect("folder icon ink")
                .0;
            }
            for pair in [(0, 1), (1, 2)] {
                let icon_delta = icon_x[pair.1] as isize - icon_x[pair.0] as isize;
                assert!(
                    (icon_delta - step).abs() <= 1,
                    "folder icon indent delta {icon_delta} != {step} ({theme} {percent}%)"
                );
            }
            // Collapsed depth 1 (mdfile) vs depth 2 (src) chevrons also shift by 16 logical px.
            let chev_delta = chev_x[2] as isize - chev_x[1] as isize;
            assert!(
                (chev_delta - step).abs() <= 1,
                "chevron indent delta {chev_delta} != {step} ({theme} {percent}%)"
            );

            // Files reserve the chevron slot without drawing a chevron, aligning icons with sibling folders.
            let row6_y = 116. + 6. * 28.; // Cargo.toml at depth 2
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(284., scale),
                    dev(row6_y + 6., scale),
                    dev(296., scale),
                    dev(row6_y + 22., scale),
                    pal.page,
                ),
                None
            );
            assert!(
                ink_bounds(
                    &image,
                    dev(302., scale),
                    dev(row6_y + 6., scale),
                    dev(318., scale),
                    dev(row6_y + 22., scale),
                    pal.page,
                )
                .is_some()
            );

            // Selected file row 12 (PLAN.md, depth 1): empty chevron over pal.on, icon at x=286.
            let row12_y = 116. + 12. * 28.;
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(268., scale),
                    dev(row12_y + 6., scale),
                    dev(280., scale),
                    dev(row12_y + 22., scale),
                    pal.on,
                ),
                None
            );
            assert!(
                ink_bounds(
                    &image,
                    dev(286., scale),
                    dev(row12_y + 6., scale),
                    dev(302., scale),
                    dev(row12_y + 22., scale),
                    pal.on,
                )
                .is_some()
            );

            // Real pane columns: Date, Type and right-aligned Size on files; empty Size on folders.
            for (row_idx, bg) in [(6usize, pal.page), (12, pal.on), (21, pal.page)] {
                let y = 116. + row_idx as f32 * 28.;
                assert!(
                    ink_bounds(
                        &image,
                        dev(856., scale),
                        dev(y + 4., scale),
                        dev(986., scale),
                        dev(y + 24., scale),
                        bg,
                    )
                    .is_some(),
                    "Date modified ink missing on row {row_idx}"
                );
                assert!(
                    ink_bounds(
                        &image,
                        dev(1006., scale),
                        dev(y + 4., scale),
                        dev(1176., scale),
                        dev(y + 24., scale),
                        bg,
                    )
                    .is_some(),
                    "Type ink missing on row {row_idx}"
                );
                let size_bounds = ink_bounds(
                    &image,
                    dev(1186., scale),
                    dev(y + 4., scale),
                    dev(1275., scale),
                    dev(y + 24., scale),
                    bg,
                )
                .expect("Size ink");
                assert!(
                    (dev(1261., scale)..=dev(1267., scale)).contains(&size_bounds.2),
                    "Size right edge {} out of range at {theme} {percent}%",
                    size_bounds.2
                );
            }
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(1186., scale),
                    dev(116. + 4., scale),
                    dev(1275., scale),
                    dev(116. + 24., scale),
                    pal.page,
                ),
                None,
                "folder rows have no Size ink"
            );

            // Inline Status::Loading row 15 (depth 1 under ref): italic faint text at x=288,
            // no chevron/icon, no Date/Type/Size columns.
            let load_y = 116. + 15. * 28.;
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(245., scale),
                    dev(load_y + 2., scale),
                    dev(287., scale),
                    dev(load_y + 26., scale),
                    pal.page,
                ),
                None,
                "Loading row should have no chevron or icon before x=288 ({theme} {percent}%)"
            );
            let load_bounds = ink_bounds(
                &image,
                dev(287., scale),
                dev(load_y + 2., scale),
                dev(400., scale),
                dev(load_y + 26., scale),
                pal.page,
            )
            .expect("Loading… text ink");
            assert!(
                (dev(287., scale)..=dev(293., scale)).contains(&load_bounds.0),
                "Loading… start x={} out of range ({theme} {percent}%)",
                load_bounds.0
            );
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(847., scale),
                    dev(load_y + 2., scale),
                    dev(1275., scale),
                    dev(load_y + 26., scale),
                    pal.page,
                ),
                None,
                "Loading row must not paint Date/Type/Size columns"
            );
            // Faint ink check: every pixel stays between pal.page and pal.faint.
            for y in load_bounds.1..=load_bounds.3 {
                for x in load_bounds.0..=load_bounds.2 {
                    let c = pixel(&image, x, y);
                    for ch in 0..3 {
                        let lo = pal.page[ch].min(pal.faint[ch]).saturating_sub(2);
                        let hi = pal.page[ch].max(pal.faint[ch]).saturating_add(2);
                        assert!(
                            (lo..=hi).contains(&c[ch]),
                            "Loading pixel {c:?} outside page..faint at ({x},{y}) ({theme} {percent}%)"
                        );
                    }
                }
            }
            // Verify Loading… is italic (pixels differ from upright Painter::text).
            let mut upright = Bitmap::new(dev(120., scale) as u32, dev(28., scale) as u32);
            {
                let mut gfx = Gfx::new();
                let mut p = Painter::new(&mut upright, &mut gfx, scale);
                p.fill(Rect::new(0., 0., 120., 28.), pal.page);
                p.text(
                    Face::Ui,
                    skin.font_size,
                    8.,
                    14. - 0.5 * p.px(),
                    "Loading…",
                    pal.faint,
                    110.,
                );
            }
            let differs = (dev(2., scale)..dev(26., scale)).any(|dy| {
                (dev(8., scale)..dev(96., scale)).any(|dx| {
                    pixel(&image, dev(280., scale) + dx, dev(load_y, scale) + dy)
                        != pixel(&upright, dx, dy)
                })
            });
            assert!(
                differs,
                "Loading… should render italic, not upright ({theme} {percent}%)"
            );
        }
    }

    // Hit boxes track the 22 entry rows only; Status::Loading row 15 is excluded.
    assert_eq!(d.hits.len(), 22);
    assert!(d.hits.iter().all(|(row, _, _)| *row != 15));
    let hit_icon_x = |row: usize| d.hits.iter().find(|(r, _, _)| *r == row).unwrap().1.x;
    assert_eq!(hit_icon_x(0), 270.);
    assert_eq!(hit_icon_x(3), 286.);
    assert_eq!(hit_icon_x(5), 302.);
}

#[test]
fn failed_status_row_and_status_rows_ignore_selection_hover_focus() {
    let root = PathBuf::from("root");
    let alpha = root.join("alpha");
    let beta = root.join("beta");
    let gamma = root.join("gamma");
    let outer = root.join("outer");
    let inner = outer.join("inner");
    let t = sample_time;

    let root_listing = TreeFolder::new(
        root.clone(),
        vec![
            TreeItem::folder("alpha", t(0)),
            TreeItem::folder("beta", t(10)),
            TreeItem::folder("gamma", t(20)),
            TreeItem::folder("outer", t(30)),
            TreeItem::file("zeta.txt", 4, t(40)),
        ],
    );
    let outer_listing = TreeFolder::new(outer.clone(), vec![TreeItem::folder("inner", t(50))]);

    let projection = Projection::new(
        &root,
        &root_listing,
        [
            (alpha.as_path(), Branch::Loading),
            (beta.as_path(), Branch::Failed("Access is denied")),
            (gamma.as_path(), Branch::Failed("")),
            (outer.as_path(), Branch::Listed(&outer_listing)),
            (inner.as_path(), Branch::Failed("Network path not found")),
        ],
    );
    // Rows:
    // 0: alpha (d=0, exp)
    // 1: Status::Loading (d=1)
    // 2: beta (d=0, exp)
    // 3: Status::Failed("Access is denied") (d=1)
    // 4: gamma (d=0, exp)
    // 5: Status::Failed("") (d=1)
    // 6: outer (d=0, exp)
    // 7: inner (d=1, exp)
    // 8: Status::Failed("Network path not found") (d=2)
    // 9: zeta.txt (d=0)
    assert_eq!(projection.len(), 10);
    assert_eq!(projection.entry_count(), 6);

    let skin = Skin::look_a();
    let mut d = Details::new(skin);
    d.layout((1280., 800.), projection.len());
    // Deliberately point selection+cursor at Loading (row 1) and hover at Failed (row 3).
    d.selected.edit().select_only(1);
    d.keyboard = true;
    d.pointer = (500., 116. + 3. * 28. + 14.);

    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for percent in [100u32, 125, 150] {
            let scale = percent as f32 / 100.;
            let image = paint_frame(&mut d, &projection, &pal, percent, None, true);

            // Status rows must never render selection, hover or focus outline.
            let load_y = 116. + 28.;
            assert_eq!(
                pixel(&image, dev(500., scale), dev(load_y, scale)),
                pal.page
            );
            assert_eq!(
                pixel(&image, dev(500., scale), dev(load_y + 14., scale)),
                pal.page
            );
            let fail_y = 116. + 3. * 28.;
            assert_eq!(
                pixel(&image, dev(500., scale), dev(fail_y, scale)),
                pal.page
            );
            assert_eq!(
                pixel(&image, dev(244., scale), dev(fail_y + 14., scale)),
                pal.page
            );

            // Row 3 (Failed at d=1): warning icon in [286, 302) and message in [310, 520), both warm warn ink.
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(245., scale),
                    dev(fail_y + 4., scale),
                    dev(284., scale),
                    dev(fail_y + 24., scale),
                    pal.page,
                ),
                None,
                "Failed row has no chevron left of its warning icon ({theme} {percent}%)"
            );
            assert!(
                has_warm_ink(
                    &image,
                    dev(286., scale),
                    dev(fail_y + 6., scale),
                    dev(302., scale),
                    dev(fail_y + 22., scale),
                ),
                "Failed row missing warn icon at d=1 ({theme} {percent}%)"
            );
            assert!(
                has_warm_ink(
                    &image,
                    dev(310., scale),
                    dev(fail_y + 4., scale),
                    dev(500., scale),
                    dev(fail_y + 24., scale),
                ),
                "Failed row missing warn text at d=1 ({theme} {percent}%)"
            );
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(847., scale),
                    dev(fail_y + 2., scale),
                    dev(1275., scale),
                    dev(fail_y + 26., scale),
                    pal.page,
                ),
                None,
                "Failed row must not paint Date/Type/Size columns"
            );

            // Row 5 (Failed("") at d=1): renders fallback text in addition to warning icon.
            let empty_fail_y = 116. + 5. * 28.;
            assert!(has_warm_ink(
                &image,
                dev(286., scale),
                dev(empty_fail_y + 6., scale),
                dev(302., scale),
                dev(empty_fail_y + 22., scale),
            ));
            assert!(has_warm_ink(
                &image,
                dev(310., scale),
                dev(empty_fail_y + 4., scale),
                dev(520., scale),
                dev(empty_fail_y + 24., scale),
            ));

            // Row 8 (Failed at d=2): warning icon indents +16 logical px to [302, 318).
            let deep_fail_y = 116. + 8. * 28.;
            assert_eq!(
                ink_bounds(
                    &image,
                    dev(245., scale),
                    dev(deep_fail_y + 4., scale),
                    dev(300., scale),
                    dev(deep_fail_y + 24., scale),
                    pal.page,
                ),
                None
            );
            assert!(has_warm_ink(
                &image,
                dev(302., scale),
                dev(deep_fail_y + 6., scale),
                dev(318., scale),
                dev(deep_fail_y + 22., scale),
            ));
            assert!(has_warm_ink(
                &image,
                dev(326., scale),
                dev(deep_fail_y + 4., scale),
                dev(560., scale),
                dev(deep_fail_y + 24., scale),
            ));
        }
    }

    // Only the 6 entry rows appear in hit boxes (never status rows 1, 3, 5, 8).
    let hit_rows: Vec<usize> = d.hits.iter().map(|(r, _, _)| *r).collect();
    assert_eq!(hit_rows, vec![0, 2, 4, 6, 7, 9]);

    // Entry rows still render selection and keyboard focus outline when focused.
    d.selected.edit().select_only(0);
    let focused = paint_frame(&mut d, &projection, &LIGHT, 100, None, true);
    assert_eq!(pixel(&focused, 500, 116), LIGHT.accent);
    assert_eq!(pixel(&focused, 500, 117), LIGHT.on);
}

#[test]
fn deep_indent_clips_inside_name_column_and_hidden_entries_dim() {
    let root = PathBuf::from("deep");
    let mut dirs = Vec::new();
    let mut current = root.clone();
    for level in 0..12 {
        let next = current.join(format!("level-{level:02}"));
        dirs.push((current, next.clone()));
        current = next;
    }
    let t = sample_time;
    let mut listings: Vec<TreeFolder> = Vec::new();
    for (level, (parent, _child)) in dirs.iter().enumerate() {
        let mut items = vec![TreeItem::folder(
            &format!("level-{level:02}"),
            t(level as u64),
        )];
        if level == 1 {
            items.push(TreeItem::folder("visible-dir", t(90)));
            items.push(TreeItem::folder("secret-dir", t(100)).hidden());
        }
        listings.push(TreeFolder::new(parent.clone(), items));
    }
    let deepest_dir = dirs.last().unwrap().1.clone();
    let deepest_listing = TreeFolder::new(
        deepest_dir.clone(),
        vec![TreeItem::file(
            "deep-leaf-with-a-very-long-name.rs",
            3,
            t(200),
        )],
    );

    let mut expanded: Vec<(&Path, Branch<'_>)> = Vec::new();
    for level in 0..11 {
        expanded.push((
            dirs[level].1.as_path(),
            Branch::Listed(&listings[level + 1]),
        ));
    }
    expanded.push((deepest_dir.as_path(), Branch::Listed(&deepest_listing)));
    let projection = Projection::new(&root, &listings[0], expanded);

    let skin = Skin::look_a();
    let mut d = Details::new(skin);
    d.layout((1280., 800.), projection.len());
    // Narrow Name column to its 180 px minimum so depth 11/12 exceeds the Name cell.
    d.table.set_width(0, 180.);
    let cell0_right = d.table.cell(d.grid(d.body), 0).right();
    assert_eq!(cell0_right, 244. + 180.);

    for pal in [LIGHT, DARK] {
        for percent in [100u32, 125, 150] {
            let scale = percent as f32 / 100.;
            let image = paint_frame(&mut d, &projection, &pal, percent, None, false);

            // Column 1 left padding [cell0_right, cell0_right + 8) must stay free of Name-column bleed.
            for row_idx in 0..projection.len() {
                let y = 116. + row_idx as f32 * 28.;
                assert_eq!(
                    ink_bounds(
                        &image,
                        dev(cell0_right, scale),
                        dev(y + 2., scale),
                        dev(cell0_right + 8., scale),
                        dev(y + 26., scale),
                        pal.page,
                    ),
                    None,
                    "row {row_idx} bled past Name column at {percent}%"
                );
            }

            // Hidden collapsed sibling folder at depth 1 (secret-dir) dims chevron,
            // folder icon and name relative to visible collapsed sibling (visible-dir).
            let visible_row = projection
                .row_of(&dirs[1].0.join("visible-dir"))
                .expect("visible-dir row");
            let hidden_row = projection
                .row_of(&dirs[1].0.join("secret-dir"))
                .expect("secret-dir row");
            let vis_y = 116. + visible_row as f32 * 28.;
            let hid_y = 116. + hidden_row as f32 * 28.;
            for (label, x0, x1) in [
                ("chevron", 268., 280.),
                ("icon", 286., 302.),
                ("name", 310., 420.),
            ] {
                let vis_contrast = region_contrast(
                    &image,
                    dev(x0, scale),
                    dev(vis_y + 4., scale),
                    dev(x1, scale),
                    dev(vis_y + 24., scale),
                    pal.page,
                );
                let hid_contrast = region_contrast(
                    &image,
                    dev(x0, scale),
                    dev(hid_y + 4., scale),
                    dev(x1, scale),
                    dev(hid_y + 24., scale),
                    pal.page,
                );
                assert!(
                    hid_contrast > 0 && hid_contrast < vis_contrast,
                    "hidden {label} contrast {hid_contrast} should be dimmed below visible {vis_contrast}"
                );
            }
        }
    }

    // All hit rectangles remain clamped inside column 0.
    assert!(
        d.hits
            .iter()
            .all(|(_, icon, label)| icon.right() <= cell0_right && label.right() <= cell0_right)
    );
}
