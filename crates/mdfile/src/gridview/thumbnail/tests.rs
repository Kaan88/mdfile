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
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

type Reader = dyn Fn(
        &Path,
        u64,
        Option<SystemTime>,
        Option<SystemTime>,
        usize,
        &dyn Fn() -> bool,
    ) -> io::Result<Vec<u8>>
    + Send
    + Sync;

/// Bytes only. The file behind them never changes.
struct Bytes(Arc<Reader>);

const FILE: FileIdentity = FileIdentity {
    volume: 1,
    id: [1; 16],
    change: 1,
};

impl Source for Bytes {
    fn run(&self, job: &mut dyn FnMut()) -> io::Result<()> {
        job();
        Ok(())
    }

    fn read(
        &self,
        file: &Listed<'_>,
        max: usize,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<(Vec<u8>, FileIdentity)> {
        (self.0)(file.path, file.size, file.modified, file.created, max, stop)
            .map(|bytes| (bytes, FILE))
    }

    fn recheck(&self, _: &Listed<'_>, _: &FileIdentity, _: &dyn Fn() -> bool) -> io::Result<()> {
        Ok(())
    }
}

impl Controller {
    fn new(read: Arc<Reader>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_source(Arc::new(Bytes(read)), wake)
    }

    fn activate(&mut self, folder: &Path) {
        self.open(folder, SystemTime::now(), Arc::default());
    }
}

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
                cut: None,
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
    c.poll();
    c.invalidate(&Path::new("photos").join("x.png"));
    // Left: the picture of the other name, and the icon of the refused size.
    let failed = |slot: &&Slot| matches!(slot.state, State::Failed);
    assert_eq!(c.slots.iter().filter(failed).count(), 1);
    assert!(
        c.slots
            .iter()
            .filter(|slot| !failed(slot))
            .all(|slot| { slot.key.path == Path::new("photos").join("X.png").as_os_str() })
    );
    assert_eq!(c.slots.len(), 2);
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
                cut: None,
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
                cut: None,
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
                cut: None,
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

/// Files as (picture, identity). `log` holds R(ead) or C(heck) and the name.
#[derive(Default)]
struct Disk {
    files: Mutex<Vec<(String, &'static [u8], FileIdentity)>>,
    log: Mutex<Vec<String>>,
    scans: Mutex<Vec<SystemTime>>,
}

impl Disk {
    fn put(&self, name: &str, data: &'static [u8], id: u8, change: i64) {
        let mut files = self.files.lock().unwrap();
        files.retain(|f| f.0 != name);
        let id = FileIdentity {
            volume: 1,
            id: [id; 16],
            change,
        };
        files.push((name.into(), data, id));
    }

    fn find(&self, kind: char, file: &Listed<'_>) -> io::Result<(Vec<u8>, FileIdentity)> {
        let name = file.path.file_name().unwrap().to_str().unwrap();
        self.log.lock().unwrap().push(format!("{kind}{name}"));
        self.scans.lock().unwrap().push(file.scanned);
        let files = self.files.lock().unwrap();
        let found = files.iter().find(|f| f.0 == name);
        found
            .map(|f| (f.1.to_vec(), f.2))
            .ok_or(io::ErrorKind::NotFound.into())
    }

    fn log(&self) -> Vec<String> {
        let mut log = std::mem::take(&mut *self.log.lock().unwrap());
        log.sort();
        log
    }
}

impl Source for Disk {
    fn run(&self, job: &mut dyn FnMut()) -> io::Result<()> {
        job();
        Ok(())
    }

    fn read(
        &self,
        file: &Listed<'_>,
        _: usize,
        _: &dyn Fn() -> bool,
    ) -> io::Result<(Vec<u8>, FileIdentity)> {
        self.find('R', file)
    }

    fn recheck(
        &self,
        file: &Listed<'_>,
        was: &FileIdentity,
        _: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        if self.find('C', file)?.1 == *was {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}

fn on_disk() -> (Arc<Disk>, Controller) {
    let disk = Arc::new(Disk::default());
    let mut c = Controller::with_source(disk.clone(), || {});
    c.activate(Path::new("photos"));
    (disk, c)
}

/// One draw of these rows: '#' picture, '.' pending, '-' icon.
fn show(c: &mut Controller, names: &[&str]) -> String {
    let mut f = c.frame(1.);
    for name in names {
        f.mark_visible(&file(name), 64);
    }
    f.finish_visibility();
    let mut out = String::new();
    for (i, name) in names.iter().enumerate() {
        out.push(match f.request(i, &file(name), 64) {
            Thumbnail::Ready(_) => '#',
            Thumbnail::Pending => '.',
            Thumbnail::Icon => '-',
        });
    }
    out
}

#[test]
fn a_new_scan_compares_every_file_and_drops_a_swapped_one() {
    const JUNK: &[u8] = &[7; PNG.len()];
    let (disk, mut c) = on_disk();
    disk.put("same.png", PNG, 1, 10);
    disk.put("swap.png", PNG, 2, 10);
    disk.put("junk.png", JUNK, 3, 10);
    let names = ["same.png", "swap.png", "junk.png"];
    assert_eq!(show(&mut c, &names), "...");
    idle(&c);
    assert_eq!(show(&mut c, &names), "##-");
    assert_eq!(disk.log(), ["Rjunk.png", "Rsame.png", "Rswap.png"]);

    // Another file under the same name, size and dates.
    disk.put("swap.png", JUNK, 4, 20);
    let later = UNIX_EPOCH + Duration::from_secs(9);
    disk.scans.lock().unwrap().clear();
    c.refresh(later);
    // Nothing has said yet that any of them changed.
    assert_eq!(show(&mut c, &names), "##-");
    idle(&c);
    assert_eq!(disk.log(), ["Cjunk.png", "Csame.png", "Cswap.png"]);
    assert_eq!(*disk.scans.lock().unwrap(), [later; 3]);
    // The first draw that can know drops the old picture and reads anew.
    assert_eq!(show(&mut c, &names), "#.-");
    idle(&c);
    assert_eq!(disk.log(), ["Rswap.png"]);
    assert_eq!(show(&mut c, &names), "#--");
    // Proved for this scan: no more disk work.
    assert_eq!(show(&mut c, &names), "#--");
    idle(&c);
    assert!(disk.log().is_empty());
    assert_eq!(c.pending, 0);

    // Rewritten in place with the old size and dates.
    disk.put("same.png", JUNK, 1, 30);
    c.refresh(later);
    show(&mut c, &names);
    idle(&c);
    assert_eq!(show(&mut c, &names), ".--");
    c.retire();
    assert_eq!((c.retained, c.pending), (0, 0));
}

#[test]
fn a_watch_report_hides_what_it_names_at_once() {
    let (disk, mut c) = on_disk();
    let names = ["a.png", "b.png"];
    for name in names {
        disk.put(name, PNG, 1, 10);
    }
    show(&mut c, &names);
    idle(&c);
    assert_eq!(show(&mut c, &names), "##");
    c.touch(&Touched {
        all: false,
        paths: vec![Path::new("photos").join("a.png")],
    });
    assert_eq!(show(&mut c, &names), ".#");
    // A report also voids a read that may have started before it.
    idle(&c);
    c.touch(&Touched {
        all: false,
        paths: vec![Path::new("photos").join("a.png")],
    });
    assert!(!c.poll());
    assert_eq!(show(&mut c, &names), ".#");
    idle(&c);
    assert_eq!(show(&mut c, &names), "##");
    c.touch(&Touched {
        all: true,
        paths: vec![],
    });
    assert_eq!((c.slots.len(), c.retained, c.pending), (0, 0, 0));
    assert!(c.active());
    assert_eq!(show(&mut c, &names), "..");
}

#[test]
fn a_refused_file_waits_for_the_next_scan() {
    let (disk, mut c) = on_disk();
    assert_eq!(show(&mut c, &["late.png"]), ".");
    idle(&c);
    disk.put("late.png", PNG, 1, 10);
    for _ in 0..3 {
        assert_eq!(show(&mut c, &["late.png"]), "-");
        idle(&c);
    }
    assert_eq!(disk.log(), ["Rlate.png"]);
    c.refresh(SystemTime::now());
    // Read again behind its icon.
    assert_eq!(show(&mut c, &["late.png"]), "-");
    idle(&c);
    assert_eq!(show(&mut c, &["late.png"]), "#");
    assert_eq!(disk.log(), ["Rlate.png"]);
}

#[test]
fn icons_of_refused_and_undecodable_files_never_blink() {
    let (disk, mut c) = on_disk();
    disk.put("junk.png", &[7; PNG.len()], 1, 10);
    let names = ["cloud.png", "junk.png"];
    show(&mut c, &names);
    idle(&c);
    assert_eq!(show(&mut c, &names), "--");
    let (retained, path) = (c.retained, Path::new("photos").join("cloud.png"));
    let junk = Path::new("photos").join("junk.png");
    disk.log();
    for round in 0..12 {
        match round % 4 {
            0 => c.refresh(SystemTime::now()),
            1 => c.touch(&Touched {
                all: true,
                paths: vec![],
            }),
            2 => c.touch(&Touched {
                all: false,
                paths: vec![path.clone(), junk.clone()],
            }),
            // Replaced in place: the comparison fails and it is read anew.
            _ => {
                disk.put("junk.png", &[8; PNG.len()], 1, 20 + round);
                c.refresh(SystemTime::now());
            }
        }
        // Before, during and after each background attempt.
        for _ in 0..4 {
            assert_eq!(show(&mut c, &names), "--", "round {round}");
            assert!(c.retained <= BUDGET);
            // Scrolling away gives the attempt's reservation back.
            if round % 2 == 0 {
                show(&mut c, &[]);
                assert_eq!((c.pending, c.retained), (0, retained));
            }
            assert_eq!(show(&mut c, &names), "--");
            idle(&c);
        }
        assert!(disk.log().contains(&"Rcloud.png".into()));
        assert_eq!((c.pending, c.retained), (0, retained));
    }
}

#[test]
fn a_running_read_outlives_new_scans_and_is_then_compared() {
    type Log = Arc<Mutex<Vec<(char, String, SystemTime)>>>;
    struct Gated {
        started: mpsc::Sender<mpsc::Sender<()>>,
        log: Log,
    }
    impl Gated {
        fn note(&self, kind: char, file: &Listed<'_>) {
            let name = file.path.file_name().unwrap().to_str().unwrap();
            let line = (kind, name.to_owned(), file.scanned);
            self.log.lock().unwrap().push(line);
        }
    }
    impl Source for Gated {
        fn run(&self, job: &mut dyn FnMut()) -> io::Result<()> {
            job();
            Ok(())
        }
        fn read(
            &self,
            file: &Listed<'_>,
            _: usize,
            _: &dyn Fn() -> bool,
        ) -> io::Result<(Vec<u8>, FileIdentity)> {
            self.note('R', file);
            let (release, wait) = mpsc::channel();
            self.started.send(release).unwrap();
            wait.recv_timeout(WAIT).unwrap();
            Ok((PNG.to_vec(), FILE))
        }
        fn recheck(
            &self,
            file: &Listed<'_>,
            _: &FileIdentity,
            _: &dyn Fn() -> bool,
        ) -> io::Result<()> {
            self.note('C', file);
            Ok(())
        }
    }
    let (started, rx) = mpsc::channel();
    let log = Log::default();
    let source = Gated {
        started,
        log: log.clone(),
    };
    let mut c = Controller::with_source(Arc::new(source), || {});
    let at = |s| UNIX_EPOCH + Duration::from_secs(s);
    c.open(Path::new("photos"), at(1), Arc::default());
    let names = ["a.png", "b.png", "c.png"];
    assert_eq!(show(&mut c, &names), "...");
    // Two are running and one is queued while the folder keeps changing.
    let running = [
        rx.recv_timeout(WAIT).unwrap(),
        rx.recv_timeout(WAIT).unwrap(),
    ];
    for s in 2..5 {
        c.refresh(at(s));
        assert_eq!(show(&mut c, &names), "...");
        assert_eq!(c.pending, 3);
    }
    for release in running {
        release.send(()).unwrap();
    }
    rx.recv_timeout(WAIT).unwrap().send(()).unwrap();
    idle(&c);
    assert_eq!(show(&mut c, &names), "###");
    idle(&c);
    assert_eq!(show(&mut c, &names), "###");
    idle(&c);
    let mut log = log.lock().unwrap().clone();
    log.sort();
    let line = |kind, name: &str, s| (kind, name.to_owned(), at(s));
    // The queued one started under the last scan and needs no comparison.
    assert_eq!(
        log,
        [
            line('C', "a.png", 4),
            line('C', "b.png", 4),
            line('R', "a.png", 1),
            line('R', "b.png", 1),
            line('R', "c.png", 4),
        ]
    );
}

#[test]
fn a_result_drained_by_a_partial_paint_still_asks_for_a_redraw() {
    let (disk, mut c) = on_disk();
    disk.put("a.png", PNG, 1, 10);
    show(&mut c, &["a.png"]);
    idle(&c);
    // Any paint takes the result, even one clipped to the sidebar.
    let _ = c.frame(1.);
    assert!(c.changed());
    assert!(!c.changed());
}

#[test]
fn scrolling_away_cancels_a_comparison_but_keeps_the_picture() {
    let (disk, mut c) = on_disk();
    let names: Vec<_> = (0..40).map(|i| format!("{i}.png")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    for name in &names {
        disk.put(name, PNG, 1, 10);
    }
    let settle = |c: &mut Controller| {
        while show(c, &names).contains('.') || c.pending > 0 {
            idle(c);
        }
    };
    settle(&mut c);
    assert_eq!(disk.log().len(), 40);
    let retained = c.retained;
    c.refresh(SystemTime::now());
    assert_eq!(show(&mut c, &names), "#".repeat(40));
    assert_eq!(c.pending, OUTSTANDING);
    assert_eq!(show(&mut c, &[]), "");
    assert_eq!(c.pending, 0);
    assert_eq!((c.slots.len(), c.retained), (40, retained));
    idle(&c);
    disk.log();
    // All of them are compared, in batches, and none is read again.
    settle(&mut c);
    assert!(c.slots.iter().all(|s| s.proved == c.epoch));
    assert!(disk.log().iter().all(|line| line.starts_with('C')));
    assert_eq!(c.retained, retained);
}

#[test]
fn a_retired_drive_takes_its_pictures_before_the_window_hears_of_it() {
    let (disk, mut c) = on_disk();
    disk.put("a.png", PNG, 1, 10);
    let gone = Arc::new(AtomicBool::new(false));
    c.open(Path::new("photos"), SystemTime::now(), gone.clone());
    show(&mut c, &["a.png"]);
    idle(&c);
    assert_eq!(show(&mut c, &["a.png"]), "#");
    gone.store(true, Ordering::Release);
    assert_eq!(show(&mut c, &["a.png"]), "-");
    assert!(!c.active());
    disk.log();
    // Work admitted against a drive that has already gone reads nothing.
    c.open(Path::new("photos"), SystemTime::now(), Arc::default());
    let job = Job {
        key: Arc::new(c.frame(1.).key(&file("a.png"), 64).unwrap()),
        epoch: Arc::new(Epoch {
            number: 0,
            scanned: SystemTime::now(),
            gone,
        }),
        was: None,
    };
    assert!(matches!(
        job.load(&*disk, &AtomicBool::new(false)),
        Done::Refused
    ));
    assert!(disk.log().is_empty());
}

#[test]
fn a_job_that_cannot_run_at_low_priority_shows_no_picture() {
    struct Loud(Disk);
    impl Source for Loud {
        fn run(&self, job: &mut dyn FnMut()) -> io::Result<()> {
            job();
            Err(io::ErrorKind::Other.into())
        }
        fn read(
            &self,
            file: &Listed<'_>,
            max: usize,
            stop: &dyn Fn() -> bool,
        ) -> io::Result<(Vec<u8>, FileIdentity)> {
            self.0.read(file, max, stop)
        }
        fn recheck(
            &self,
            _: &Listed<'_>,
            _: &FileIdentity,
            _: &dyn Fn() -> bool,
        ) -> io::Result<()> {
            Ok(())
        }
    }
    let disk = Disk::default();
    disk.put("a.png", PNG, 1, 10);
    let mut c = Controller::with_source(Arc::new(Loud(disk)), || {});
    c.activate(Path::new("photos"));
    show(&mut c, &["a.png"]);
    idle(&c);
    assert_eq!(show(&mut c, &["a.png"]), "-");
}

#[cfg(not(windows))]
#[test]
fn the_production_source_refuses_other_systems() {
    let mut c = Controller::with_source(Arc::new(Local), || {});
    c.activate(Path::new("/"));
    show(&mut c, &["a.png"]);
    idle(&c);
    assert_eq!(show(&mut c, &["a.png"]), "-");
}

#[test]
fn overlapping_comparisons_of_one_file_stay_separately_cancellable() {
    struct Slow {
        started: mpsc::Sender<mpsc::Sender<()>>,
        stopped: mpsc::Sender<bool>,
    }
    impl Source for Slow {
        fn run(&self, job: &mut dyn FnMut()) -> io::Result<()> {
            job();
            Ok(())
        }
        fn read(
            &self,
            _: &Listed<'_>,
            _: usize,
            _: &dyn Fn() -> bool,
        ) -> io::Result<(Vec<u8>, FileIdentity)> {
            Ok((PNG.to_vec(), FILE))
        }
        fn recheck(
            &self,
            _: &Listed<'_>,
            _: &FileIdentity,
            stop: &dyn Fn() -> bool,
        ) -> io::Result<()> {
            let (release, wait) = mpsc::channel();
            self.started.send(release).unwrap();
            wait.recv_timeout(WAIT).unwrap();
            self.stopped.send(stop()).unwrap();
            Ok(())
        }
    }
    let (started, rx) = mpsc::channel();
    let (stopped, cancelled) = mpsc::channel();
    let mut c = Controller::with_source(Arc::new(Slow { started, stopped }), || {});
    c.activate(Path::new("photos"));
    show(&mut c, &["a.png"]);
    idle(&c);
    assert!(c.poll());
    let compare = |c: &mut Controller| {
        c.refresh(SystemTime::now());
        assert_eq!(show(c, &["a.png"]), "#");
    };
    compare(&mut c);
    let first = rx.recv_timeout(WAIT).unwrap();
    compare(&mut c);
    let second = rx.recv_timeout(WAIT).unwrap();
    first.send(()).unwrap();
    assert!(cancelled.recv_timeout(WAIT).unwrap());
    // The third takes the first one's thread. Only then is the second void.
    compare(&mut c);
    let third = rx.recv_timeout(WAIT).unwrap();
    second.send(()).unwrap();
    assert!(cancelled.recv_timeout(WAIT).unwrap());
    third.send(()).unwrap();
    assert!(!cancelled.recv_timeout(WAIT).unwrap());
    idle(&c);
    assert!(c.poll());
    assert_eq!((c.pending, c.slots[0].proved), (0, c.epoch));
}
