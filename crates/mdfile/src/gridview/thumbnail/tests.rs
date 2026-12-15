use super::*;
use crate::{
    gridview::{Layout, Size, Style},
    skin::Skin,
};
use mdshared_app::dirlist::Attributes;
use mdshared_text::Bitmap;
use mdshared_ui::{
    gfx::{Gfx, Painter, Rect},
    theme::LIGHT,
};
use std::{
    ffi::OsStr,
    sync::mpsc,
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

// Synthetic opaque red 4x2 PNG and 50% grey 8x4 JPEG.
const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 127, 168, 125, 99, 0, 0, 0, 19, 73, 68, 65, 84, 120, 156, 99, 252, 207, 192, 240, 159, 1,
    9, 48, 49, 160, 1, 0, 63, 39, 2, 2, 234, 156, 60, 177, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];
const JPEG: &[u8] = &[
    255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 255, 219, 0, 67, 0, 8,
    6, 6, 7, 6, 5, 8, 7, 7, 7, 9, 9, 8, 10, 12, 20, 13, 12, 11, 11, 12, 25, 18, 19, 15, 20, 29, 26,
    31, 30, 29, 26, 28, 28, 32, 36, 46, 39, 32, 34, 44, 35, 28, 28, 40, 55, 41, 44, 48, 49, 52, 52,
    52, 31, 39, 57, 61, 56, 50, 60, 46, 51, 52, 50, 255, 192, 0, 11, 8, 0, 4, 0, 8, 1, 1, 17, 0,
    255, 196, 0, 20, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 196, 0, 20, 16, 1,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 218, 0, 8, 1, 1, 0, 0, 63, 0, 63, 255,
    217,
];
const WAIT: Duration = Duration::from_secs(5);

fn file(name: &str) -> CompactEntry<'_> {
    CompactEntry {
        name: OsStr::new(name),
        kind: Kind::File,
        size: PNG.len() as u64,
        modified: Some(UNIX_EPOCH),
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

fn idle(c: &Controller) {
    let start = Instant::now();
    while c.pool.counts() != (0, 0) {
        assert!(start.elapsed() < WAIT);
        thread::yield_now();
    }
}

fn controller(reader: Arc<Reader>) -> Controller {
    let mut c = Controller::new(reader, || {});
    c.activate(Path::new("photos"));
    c
}

#[test]
fn decoded_pixels_reach_grid_and_preparation_is_precharged() {
    let (tx, rx) = mpsc::channel();
    let mut c = Controller::new(
        Arc::new(|path, size, modified, created, max, _| {
            assert_eq!(modified, Some(UNIX_EPOCH));
            assert_eq!(created, None);
            assert_eq!(max, MAX_ENCODED);
            let data = if path == Path::new("photos").join("red.PNG") {
                PNG
            } else {
                JPEG
            };
            assert_eq!(data.len() as u64, size);
            Ok(data.to_vec())
        }),
        move || {
            let _ = tx.send(());
        },
    );
    c.activate(Path::new("photos"));
    let mut bitmap = Bitmap::new(475, 218);
    let mut gfx = Gfx::new();
    let layout = Layout::new(Rect::new(0., 0., 380., 174.), Size::Medium, 2, 0.);
    let mut draw = |c: &mut Controller| {
        layout.draw(
            &mut Painter::new(&mut bitmap, &mut gfx, 1.25),
            &Style {
                skin: &Skin::look_a(),
                pal: &LIGHT,
                selected: &Default::default(),
                hover: None,
            },
            |i| {
                Some(if i == 0 {
                    file("red.PNG")
                } else {
                    CompactEntry {
                        size: JPEG.len() as u64,
                        ..file("grey.jpeg")
                    }
                })
            },
            &mut c.frame(1.25),
        );
    };
    draw(&mut c);
    rx.recv_timeout(WAIT).unwrap();
    idle(&c);
    assert!(c.poll());
    let before = c.retained;
    assert!(before >= 2 * 120 * 120 * 4 + (8 + 32) * 4);
    draw(&mut c);
    assert_eq!(c.retained, before);
    let pixel = |x: usize| {
        let i = 4 * (85 * 475 + x);
        [bitmap.pixels[i + 2], bitmap.pixels[i + 1], bitmap.pixels[i]]
    };
    assert_eq!(pixel(88), [255, 0, 0]);
    assert_eq!(pixel(238), [128; 3]);
}

#[test]
fn identity_uses_exact_name_stamps_scale_and_edge_not_position() {
    let mut c = controller(Arc::new(|_, _, _, _, _, _| Ok(PNG.to_vec())));
    let entry = file("x.png");
    let mut f = c.frame(1.);
    for i in 0..20 {
        assert!(matches!(f.request(i, &entry, 2), Thumbnail::Pending));
    }
    idle(&c);
    assert_eq!(c.pending, 1);
    let mut f = c.frame(1.);
    let Thumbnail::Ready(p) = f.request(91, &entry, 2) else {
        panic!()
    };
    assert_eq!(p.size(), (2, 1));
    for variant in [
        file("X.png"),
        CompactEntry {
            created: Some(UNIX_EPOCH),
            ..entry
        },
        CompactEntry {
            modified: None,
            ..entry
        },
        CompactEntry { size: 1, ..entry },
    ] {
        assert!(matches!(f.request(91, &variant, 2), Thumbnail::Pending));
    }
    assert!(matches!(f.request(91, &entry, 3), Thumbnail::Pending));
    assert!(matches!(
        c.frame(1.01).request(91, &entry, 2),
        Thumbnail::Pending
    ));
    idle(&c);
    c.invalidate(&Path::new("photos").join("x.png"));
    c.poll();
    assert_eq!(c.slots.len(), 1);
    assert!(matches!(
        c.frame(1.).request(0, &entry, 2),
        Thumbnail::Pending
    ));
    c.retire();
    assert!(matches!(c.frame(1.).request(0, &entry, 2), Thumbnail::Icon));
    assert_eq!((c.retained, c.pending), (0, 0));
}

#[test]
#[cfg(windows)]
fn native_names_survive_lossy_display_collisions() {
    use std::os::windows::ffi::OsStringExt;
    let mut name = OsString::from_wide(&[0xd800]);
    name.push(".png");
    let display = name.to_string_lossy();
    let mut c = controller(Arc::new(|_, _, _, _, _, _| Ok(PNG.to_vec())));
    let mut f = c.frame(1.);
    f.request(
        0,
        &CompactEntry {
            name: &name,
            ..file("unused.png")
        },
        96,
    );
    f.request(1, &file(&display), 96);
    idle(&c);
    c.invalidate(&Path::new("photos").join(display.as_ref()));
    assert!(c.poll());
    assert_eq!(c.slots.len(), 1);
    assert_eq!(
        c.slots[0].key.path,
        Path::new("photos").join(&name).as_os_str()
    );
}

#[test]
fn oversized_header_and_wrong_length_fall_back_without_retry() {
    // Valid 8193x1 monochrome PNG: over our side limit despite its tiny payload.
    const WIDE: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 32, 1, 0, 0, 0, 1, 1,
        0, 0, 0, 0, 177, 242, 118, 243, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 96, 24, 5, 163,
        96, 20, 140, 92, 0, 0, 4, 2, 0, 1, 20, 133, 86, 53, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
        96, 130,
    ];
    assert!(image::decode(WIDE, Limits::DEFAULT).is_ok());
    let mut c = controller(Arc::new(|path, _, _, _, _, _| {
        Ok(if path.ends_with("wide.png") {
            WIDE
        } else {
            PNG
        }
        .to_vec())
    }));
    let mut f = c.frame(1.);
    let wide = CompactEntry {
        size: WIDE.len() as u64,
        ..file("wide.png")
    };
    let changed = CompactEntry {
        size: 1,
        ..file("changed.png")
    };
    f.request(0, &wide, 96);
    f.request(1, &changed, 96);
    idle(&c);
    let mut f = c.frame(1.);
    assert!(matches!(f.request(0, &wide, 96), Thumbnail::Icon));
    assert!(matches!(f.request(1, &changed, 96), Thumbnail::Icon));
    assert_eq!(c.pending, 0);
}

#[test]
fn ineligible_rows_never_submit_and_failures_are_bounded() {
    let mut c = controller(Arc::new(|path, _, _, _, _, _| {
        if path.ends_with("bad.png") {
            Ok(vec![0; PNG.len()])
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }));
    let mut bad = file("cloud.png");
    bad.attributes.placeholder = true;
    for entry in [
        bad,
        file("a.gif"),
        file("../a.png"),
        file("a:b.jpg"),
        CompactEntry {
            size: MAX_ENCODED as u64 + 1,
            ..file("big.png")
        },
    ] {
        assert!(matches!(
            c.frame(1.).request(0, &entry, 96),
            Thumbnail::Icon
        ));
    }
    assert!(c.slots.is_empty());
    for i in 0..=SLOTS {
        let name = format!("{i}.jpg");
        c.frame(1.).request(i, &file(&name), 96);
        idle(&c);
    }
    let entry = file("bad.png");
    c.frame(1.).request(0, &entry, 96);
    idle(&c);
    assert!(matches!(
        c.frame(1.).request(1, &entry, 96),
        Thumbnail::Icon
    ));
    assert_eq!(c.slots.len(), SLOTS);
    assert_eq!(c.pending, 0);
    assert!(c.slots.iter().all(|s| matches!(s.state, State::Failed)));
}

#[test]
fn reverse_scroll_keeps_four_prepared_squares_without_rereading() {
    // Black 768x768 monochrome PNG.
    let mut png = vec![
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 3, 0, 0, 0, 3, 0, 1, 0,
        0, 0, 0, 187, 250, 61, 35, 0, 0, 0, 95, 73, 68, 65, 84, 120, 156, 237, 193, 1, 13, 0, 0, 0,
        194, 160, 247, 79, 109, 14, 55, 160,
    ];
    png.resize(130, 0);
    png.extend([
        190, 13, 35, 15, 0, 1, 127, 202, 121, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ]);
    let size = png.len() as u64;
    let (tx, rx) = mpsc::channel();
    let mut c = controller(Arc::new(move |path, _, _, _, _, _| {
        tx.send(path.to_owned()).unwrap();
        Ok(png.clone())
    }));
    let mut bitmap = Bitmap::new(4400, 1080);
    let mut gfx = Gfx::new();
    let layout = Layout::new(Rect::new(0., 0., 1100., 270.), Size::Huge, 5, 0.);
    let names = ["X.png", "A.png", "B.png", "C.png", "D.png", "E.png"];
    let mut draw = |c: &mut Controller, start: usize| {
        layout.draw(
            &mut Painter::new(&mut bitmap, &mut gfx, 4.),
            &Style {
                skin: &Skin::look_a(),
                pal: &LIGHT,
                selected: &Default::default(),
                hover: None,
            },
            |i| {
                Some(CompactEntry {
                    size,
                    ..file(names[start + i])
                })
            },
            &mut c.frame(4.),
        );
        std::array::from_fn::<_, 5, _>(|i| {
            let at = 4 * (464 * 4400 + 472 + i * 864);
            bitmap.pixels[at..at + 3] == [0; 3]
        })
    };
    draw(&mut c, 1);
    idle(&c);
    assert_eq!(draw(&mut c, 1), [true; 5]);
    assert_eq!(rx.try_iter().count(), 5);
    assert!(c.retained >= 5 * 2 * 4 * 768 * 768);
    let shifted = draw(&mut c, 0);
    idle(&c);
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [Path::new("photos").join("X.png")]
    );
    assert_eq!(shifted[1..], [true; 4]);
    assert_eq!(draw(&mut c, 0), [true; 5]);
}

#[test]
fn cancelled_long_keys_and_active_folder_fit_alongside_admissions() {
    let (tx, rx) = mpsc::channel();
    let mut c = controller(Arc::new(move |_, _, _, _, _, _| {
        let (release, wait) = mpsc::channel::<()>();
        tx.send(release).unwrap();
        let _ = wait.recv_timeout(WAIT);
        Ok(PNG.to_vec())
    }));
    let folder = PathBuf::from("a".repeat(98_000));
    c.activate(&folder);
    let mut f = c.frame(4.);
    f.request(0, &file("A.png"), 768);
    f.request(1, &file("B.png"), 768);
    let _first = rx.recv_timeout(WAIT).unwrap();
    let _second = rx.recv_timeout(WAIT).unwrap();
    let blocked: usize = c.slots.iter().map(|s| s.key.path.capacity()).sum();
    c.activate(&folder);
    let mut f = c.frame(4.);
    for i in 0..16 {
        f.request(i, &file(&format!("{i}.png")), 768);
    }
    assert!(blocked <= 2 * 101_025);
    assert_eq!(c.pending, 4);
    assert!(blocked + c.folder.as_ref().unwrap().capacity() + c.retained + 96_000 <= 24_000_000);
    c.retire();
}

#[test]
fn reverse_scroll_preserves_all_fifteen_overlapping_admissions() {
    let (tx, rx) = mpsc::channel();
    let mut c = controller(Arc::new(move |_, _, _, _, _, _| {
        let (release, wait) = mpsc::channel::<()>();
        tx.send(release).unwrap();
        let _ = wait.recv_timeout(WAIT);
        Ok(PNG.to_vec())
    }));
    let names: Vec<_> = (0..17).map(|i| format!("{i}.png")).collect();
    let pane = Rect::new(0., 0., 108., 2032.);
    let mut bitmap = Bitmap::new(108, 2032);
    let mut gfx = Gfx::new();
    let mut draw = |c: &mut Controller, scroll| {
        Layout::new(pane, Size::Small, names.len(), scroll).draw(
            &mut Painter::new(&mut bitmap, &mut gfx, 1.),
            &Style {
                skin: &Skin::look_a(),
                pal: &LIGHT,
                selected: &Default::default(),
                hover: None,
            },
            |i| Some(file(&names[i])),
            &mut c.frame(1.),
        );
    };
    draw(&mut c, 126.);
    let _first = rx.recv_timeout(WAIT).unwrap();
    let _second = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(c.pending, 16);
    let before: Vec<_> = c.slots.iter().map(|s| s.key.clone()).collect();
    draw(&mut c, 0.);
    assert_eq!(c.pending, 16);
    assert_eq!(
        before
            .iter()
            .filter(|key| c.slots.iter().any(|s| Arc::ptr_eq(&s.key, key)))
            .count(),
        15
    );
    assert!(
        c.slots
            .iter()
            .any(|s| Path::new(&s.key.path).ends_with("0.png"))
    );
    c.retire();
}

#[test]
fn sparse_and_empty_viewports_cancel_obsolete_work_but_keep_ready_images() {
    let (tx, rx) = mpsc::channel();
    let (stopped, observed) = mpsc::channel();
    let mut c = controller(Arc::new(move |path, _, _, _, _, stop| {
        if !path.ends_with("ready.png") {
            let (release, wait) = mpsc::channel::<()>();
            tx.send((path.to_owned(), release)).unwrap();
            let _ = wait.recv_timeout(WAIT);
            let _ = stopped.send(stop());
        }
        Ok(PNG.to_vec())
    }));
    c.frame(1.).request(0, &file("ready.png"), 64);
    idle(&c);
    let mut f = c.frame(1.);
    for i in 0..OUTSTANDING {
        f.request(i, &file(&format!("{i}.png")), 64);
    }
    let (_, first) = rx.recv_timeout(WAIT).unwrap();
    let (_, second) = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(c.pool.counts(), (2, 14));

    let mut bitmap = Bitmap::new(108, 142);
    let mut gfx = Gfx::new();
    let mut draw = |c: &mut Controller, width, count| {
        Layout::new(Rect::new(0., 0., width, 142.), Size::Small, count, 0.).draw(
            &mut Painter::new(&mut bitmap, &mut gfx, 1.),
            &Style {
                skin: &Skin::look_a(),
                pal: &LIGHT,
                selected: &Default::default(),
                hover: None,
            },
            |_| Some(file("new.png")),
            &mut c.frame(1.),
        );
    };
    draw(&mut c, 108., 1);
    assert_eq!(c.pool.counts(), (2, 1));
    assert_eq!(c.pending, 1);
    first.send(()).unwrap();
    assert!(observed.recv_timeout(WAIT).unwrap());
    let (path, new) = rx.recv_timeout(WAIT).unwrap();
    assert!(path.ends_with("new.png"));
    draw(&mut c, 108., 0);
    assert_eq!(c.pending, 0);
    draw(&mut c, 108., 1);
    assert_eq!(c.pool.counts(), (2, 1));
    draw(&mut c, 0., 1);
    assert_eq!(c.pool.counts(), (2, 0));
    assert_eq!(c.pending, 0);
    for release in [second, new] {
        release.send(()).unwrap();
        assert!(observed.recv_timeout(WAIT).unwrap());
    }
    idle(&c);
    assert!(!c.poll());
    assert!(matches!(
        c.frame(1.).request(0, &file("ready.png"), 64),
        Thumbnail::Ready(_)
    ));
}

#[test]
fn spawn_failure_only_rejects_work_without_any_worker() {
    let (tx, rx) = mpsc::channel();
    let mut c = controller(Arc::new(move |path, _, _, _, _, _| {
        if path.ends_with("first.png") {
            let (release, wait) = mpsc::channel();
            tx.send(release).unwrap();
            wait.recv_timeout(WAIT).unwrap();
        }
        Ok(PNG.to_vec())
    }));
    c.pool.fail_spawn = true;
    assert!(matches!(
        c.frame(1.).request(0, &file("none.png"), 64),
        Thumbnail::Icon
    ));
    assert_eq!(c.pending, 0);
    c.pool.fail_spawn = false;
    c.frame(1.).request(1, &file("first.png"), 64);
    let release = rx.recv_timeout(WAIT).unwrap();
    c.pool.fail_spawn = true;
    assert!(matches!(
        c.frame(1.).request(2, &file("second.png"), 64),
        Thumbnail::Pending
    ));
    assert_eq!(c.pool.counts(), (1, 1));
    release.send(()).unwrap();
    idle(&c);
    assert!(matches!(
        c.frame(1.).request(2, &file("second.png"), 64),
        Thumbnail::Ready(_)
    ));
}

#[test]
fn warm_idle_burst_makes_progress_while_first_read_is_blocked() {
    for _ in 0..8 {
        let (tx, rx) = mpsc::channel();
        let mut c = controller(Arc::new(move |path, _, _, _, _, _| {
            if !path.ends_with("warm.png") {
                let (release, wait) = mpsc::channel::<()>();
                tx.send(release).unwrap();
                let _ = wait.recv_timeout(WAIT);
            }
            Ok(PNG.to_vec())
        }));
        c.frame(1.).request(0, &file("warm.png"), 64);
        idle(&c);
        let mut f = c.frame(1.);
        f.request(1, &file("first.png"), 64);
        f.request(2, &file("second.png"), 64);
        let first = rx.recv_timeout(WAIT).unwrap();
        let second = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second worker stranded");
        // Leave one read blocked. Its peer must take the rest of the FIFO,
        // not just jobs assigned to one lane.
        for i in 3..=OUTSTANDING {
            f.request(i, &file(&format!("{i}.png")), 64);
        }
        second.send(()).unwrap();
        for _ in 3..=OUTSTANDING {
            rx.recv_timeout(Duration::from_secs(1))
                .unwrap()
                .send(())
                .unwrap();
        }
        first.send(()).unwrap();
        idle(&c);
    }
}

#[test]
fn blocked_pair_refresh_with_identical_identity_and_nonjoining_drop() {
    let (tx, rx) = mpsc::channel();
    let (observed, cancelled) = mpsc::channel();
    let mut c = controller(Arc::new(move |_, _, _, _, _, stop| {
        let (release, wait) = mpsc::channel();
        tx.send(release).unwrap();
        wait.recv_timeout(WAIT).unwrap();
        observed.send(stop()).unwrap();
        Ok(PNG.to_vec())
    }));
    let mut f = c.frame(1.);
    for i in 0..1000 {
        f.request(i, &file(&format!("{i}.png")), 96);
    }
    let first = rx.recv_timeout(WAIT).unwrap();
    let second = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(c.pool.counts(), (2, OUTSTANDING - 2));
    c.activate(Path::new("photos"));
    c.frame(1.).request(0, &file("0.png"), 96);
    first.send(()).unwrap();
    assert!(cancelled.recv_timeout(WAIT).unwrap());
    let new = rx.recv_timeout(WAIT).unwrap();
    assert!(!c.poll());
    assert_eq!(c.pending, 1);
    let (done, dropped) = mpsc::channel();
    thread::spawn(move || {
        drop(c);
        done.send(()).unwrap();
    });
    dropped.recv_timeout(Duration::from_secs(2)).unwrap();
    for release in [second, new] {
        release.send(()).unwrap();
        assert!(cancelled.recv_timeout(WAIT).unwrap());
    }
}

#[test]
fn scroll_pressure_includes_undrained_pixels_and_evicts_old_reservations() {
    let mut c = controller(Arc::new(|_, _, _, _, _, _| Ok(PNG.to_vec())));
    for batch in 0..50 {
        let mut f = c.frame(2.);
        for i in 0..100 {
            f.request(i, &file(&format!("{batch}-{i}.png")), 384);
        }
        idle(&c);
        assert!(c.pending <= OUTSTANDING);
        assert!(c.retained <= BUDGET);
        assert!(c.poll());
        assert!(c.retained <= BUDGET);
        assert_eq!(c.pending, 0);
        assert!(c.slots.len() <= BUDGET / (384 * 384 * 4));
    }
    assert!(matches!(
        c.frame(2.).request(0, &file("0-0.png"), 384),
        Thumbnail::Pending
    ));
    idle(&c);
    c.activate(Path::new("photos"));
    assert!(!c.poll());
    assert!(c.slots.is_empty());
}
