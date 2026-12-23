//! Thumbnails through the real pane, router and painter. Only the disk is fake,
//! except in the last test.
use super::*;
use crate::gridview::thumbnail::Source;
use mdfile_win::thumbnail::{FileIdentity, Listed};
use mdshared_app::{dirlist, dirwatch::Signal};
use std::{
    sync::{Mutex, atomic::AtomicU8},
    time::SystemTime,
};

/// Opaque red, 4x2.
const RED: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 127, 168, 125, 99, 0, 0, 0, 19, 73, 68, 65, 84, 120, 156, 99, 252, 207, 192, 240, 159, 1,
    9, 48, 49, 160, 1, 0, 63, 39, 2, 2, 234, 156, 60, 177, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];

/// Every path holds the red picture until `file` moves on to another one with
/// the same size and dates, which is not a picture at all. 9 refuses to say.
#[derive(Default)]
struct Disk {
    file: AtomicU8,
    log: Mutex<Vec<&'static str>>,
    scans: Mutex<Vec<SystemTime>>,
}

impl Disk {
    fn identity(&self) -> FileIdentity {
        FileIdentity {
            volume: 1,
            id: [self.file.load(Ordering::Relaxed); 16],
            change: 1,
        }
    }

    fn log(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.log.lock().unwrap())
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
        self.log.lock().unwrap().push("read");
        self.scans.lock().unwrap().push(file.scanned);
        let id = self.identity();
        if id.id[0] == 9 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let first = id.id[0] == 0;
        let data = if first {
            RED.into()
        } else {
            vec![7; RED.len()]
        };
        Ok((data, id))
    }

    fn recheck(&self, _: &Listed<'_>, was: &FileIdentity, _: &dyn Fn() -> bool) -> io::Result<()> {
        self.log.lock().unwrap().push("recheck");
        if *was == self.identity() {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}

struct Live {
    app: MdfileApp,
    host: Host,
    disk: Arc<Disk>,
    base: FolderPath,
    /// After the first scan was admitted and before it was installed.
    admitted: SystemTime,
    #[cfg(windows)]
    drives: Arc<mdfile_core::net::MappedDriveTable>,
    fixture: Fixture,
}

/// "child" in the first cell and "photo.png" in the second, not yet painted.
fn live(label: &str) -> Live {
    let (fixture, mut app, rx, base, drives) = isolated(label);
    fs::write(fixture.0.join("photo.png"), RED).unwrap();
    app.state.process.caches.net = mdfile_core::net::NetServices::with_classifier(drives.clone());
    app.details.set_view(View::Grid);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    let admitted = SystemTime::now();
    std::thread::sleep(Duration::from_millis(20));
    finish(&mut app, &rx);
    let host = Host::new(&mut app);
    let disk = Arc::new(Disk::default());
    let send = host.sender();
    app.thumbs
        .start_with(disk.clone(), move || send(Msg::Thumbnails));
    Live {
        app,
        host,
        disk,
        base,
        admitted,
        #[cfg(windows)]
        drives,
        fixture,
    }
}

impl Live {
    fn paint(&mut self) -> mdshared_text::Bitmap {
        let mut image = mdshared_text::Bitmap::new(1280, 800);
        let mut p = Painter::new(&mut image, &mut self.host.gfx, 1.);
        self.app
            .draw_content(&mut p, (1280., 800.), true, Instant::now());
        image
    }

    /// Is the picture in the second cell, in a frame painted now?
    fn red(&mut self) -> bool {
        let image = self.paint();
        let at = 4 * (152 * 1280 + 430);
        image.pixels[at..at + 3] == [0, 0, 255]
    }

    /// Deliver one worker wake, dropping unrelated messages.
    fn wake(&mut self) {
        loop {
            let wait = Duration::from_secs(20);
            let msg = self.host.rx.recv_timeout(wait).expect("thumbnail wake");
            if matches!(msg, Msg::Thumbnails) {
                self.app.route_message(&mut self.host, msg);
                return;
            }
        }
    }

    fn load(&mut self) {
        assert!(!self.red());
        self.wake();
        assert!(self.red());
        assert_eq!(self.disk.log(), ["read"]);
    }

    fn rescan(&mut self) {
        let serial = |app: &MdfileApp| app.pane.as_ref().unwrap().scan().map(|s| s.serial);
        let before = serial(&self.app);
        self.app.control(&mut self.host, Control::Refresh);
        self.host
            .drain_until(&mut self.app, |app| serial(app) != before);
    }
}

#[test]
fn a_live_grid_shows_a_picture_until_a_rescan_finds_another_file() {
    let mut t = live("thumbs-swap");
    t.load();
    // The bound handed to the reader is when the scan was admitted, not when
    // it completed and not when the Grid first asked.
    assert!(t.disk.scans.lock().unwrap()[0] <= t.admitted);
    // Sorting shows the same scan in another order.
    let pane = t.app.pane.as_mut().unwrap();
    pane.toggle_sort(mdfile_core::listing::Column::Modified, Instant::now());
    t.host.drain_until(&mut t.app, |app| {
        !app.pane.as_ref().unwrap().view_pending() && !app.details.blocks_listing()
    });
    assert!(t.red());
    assert!(t.disk.log().is_empty());

    // Same file: compared, never read again, visible throughout.
    t.rescan();
    assert!(t.red());
    t.wake();
    assert!(t.red());
    assert_eq!(t.disk.log(), ["recheck"]);

    // Same row, other file. Gone from the first frame that can know.
    t.disk.file.store(1, Ordering::Relaxed);
    t.rescan();
    t.red();
    t.wake();
    assert!(!t.red());
    t.wake();
    assert!(!t.red());
    assert_eq!(t.disk.log(), ["recheck", "read"]);
}

#[test]
fn the_icon_of_a_refused_file_never_changes() {
    let mut t = live("thumbs-refused");
    t.disk.file.store(9, Ordering::Relaxed);
    t.red();
    t.wake();
    // The second cell only: the status bar may tell the rescans apart.
    let cell = |t: &mut Live| -> Vec<u8> {
        let image = t.paint();
        (90..240)
            .flat_map(|y| image.pixels[4 * (y * 1280 + 370)..4 * (y * 1280 + 490)].to_vec())
            .collect()
    };
    let icon = cell(&mut t);
    assert_eq!(t.disk.log(), ["read"]);
    for _ in 0..3 {
        t.rescan();
        assert!(cell(&mut t) == icon);
        t.wake();
        assert!(cell(&mut t) == icon);
        assert_eq!(t.disk.log(), ["read"]);
    }
}

#[test]
fn a_watch_report_hides_the_picture_before_the_rescan_it_starts() {
    let mut t = live("thumbs-watch");
    t.load();
    t.disk.file.store(1, Ordering::Relaxed);
    let pane = t.app.pane.as_mut().unwrap();
    let entry = dirlist::Entry::at(t.fixture.0.join("photo.png")).unwrap();
    pane.handle_watch_report(
        pane.generation(),
        vec![Signal::Changed(dirlist::Change::Modified(entry))],
        Instant::now(),
    );
    assert!(!t.red());
}

#[test]
fn leaving_the_grid_the_folder_or_the_tab_drops_the_picture() {
    let mut t = live("thumbs-leave");
    t.load();
    // Another view.
    let shortcut = Mods {
        ctrl: true,
        shift: true,
        ..Default::default()
    };
    for digit in ['1', '2'] {
        t.host
            .event(&mut t.app, key(KeyName::Char(digit), shortcut));
        if t.app.details.grid_view() {
            t.load();
        } else {
            t.red();
            assert!(t.app.thumbs.controller().is_none());
            assert!(t.disk.log().is_empty());
        }
    }
    // Another folder, before anything is painted.
    let child = folder(t.base.join_segment("child"));
    t.app.navigate(&mut t.host, child);
    assert!(t.app.thumbs.controller().is_none());
    let home = folder(t.base.clone());
    t.app.navigate(&mut t.host, home);
    t.host.drain_until(&mut t.app, |app| {
        matches!(app.pane.as_ref().unwrap().phase(), PanePhase::Ready { .. })
            && !app.details.blocks_listing()
    });
    t.load();
    // Another tab, likewise.
    let ctrl_t = Mods {
        ctrl: true,
        ..Default::default()
    };
    t.host.event(&mut t.app, key(KeyName::Char('t'), ctrl_t));
    assert!(t.app.home());
    assert!(t.app.thumbs.controller().is_none());
}

#[test]
fn details_never_asks_for_a_picture() {
    let mut t = live("thumbs-details");
    t.app.details.set_view(View::Details);
    t.red();
    t.red();
    assert!(t.disk.log().is_empty());
}

#[cfg(windows)]
#[test]
fn network_folders_and_retired_drives_never_reach_the_reader() {
    use mdfile_core::location::PathRoot;
    use std::sync::atomic::AtomicBool;
    let mut t = live("thumbs-drive");
    let PathRoot::Drive(letter) = *t.base.root() else {
        panic!()
    };
    let gone = Arc::new(AtomicBool::new(false));
    t.app.places.fixture_retirement = Some((letter, gone.clone()));
    t.load();
    // Published, but the window has not been woken yet.
    gone.store(true, Ordering::Release);
    assert!(!t.red());
    assert!(!t.red());
    assert!(t.disk.log().is_empty());

    let mut t = live("thumbs-remote");
    t.drives.set_mapped_unc(letter, "server");
    assert!(!t.red());
    assert!(t.app.thumbs.controller().is_none());
    assert!(t.disk.log().is_empty());
}

/// The production reader on a real folder, up to the pixels.
#[cfg(windows)]
#[test]
fn the_production_reader_reaches_the_grid_and_notices_a_same_stamp_swap() {
    use crate::gridview::thumbnail::Local;
    use std::os::windows::fs::FileTimesExt;
    let (fixture, mut app, rx, _, _) = isolated("thumbs-real");
    // The reader refuses the short names TEMP can contain (RUNNER~1).
    let root = fs::canonicalize(&fixture.0).unwrap();
    let base = navigation::start_folder(std::path::Path::new(
        root.to_str().unwrap().strip_prefix(r"\\?\").unwrap(),
    ))
    .unwrap();
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let write = |path: &std::path::Path, data: &[u8]| {
        fs::write(path, data).unwrap();
        let times = fs::FileTimes::new().set_modified(date).set_created(date);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_times(times).unwrap();
    };
    write(&root.join("photo.png"), RED);
    // Files changed as a scan starts are left for the next scan.
    std::thread::sleep(Duration::from_millis(200));
    app.details.set_view(View::Grid);
    app.begin_navigation(folder(base.clone()), None, Instant::now());
    finish(&mut app, &rx);
    let host = Host::new(&mut app);
    let send = host.sender();
    app.thumbs
        .start_with(Arc::new(Local), move || send(Msg::Thumbnails));
    let mut t = Live {
        app,
        host,
        disk: Default::default(),
        base,
        admitted: SystemTime::UNIX_EPOCH,
        drives: Default::default(),
        fixture,
    };
    let until = |t: &mut Live, red: bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while t.red() != red {
            assert!(Instant::now() < end, "red: {red}");
            while let Ok(msg) = t.host.rx.try_recv() {
                t.app.route_message(&mut t.host, msg);
            }
            t.app.poll_listing(&mut t.host);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until(&mut t, true);

    // Swap in a file that no listing can tell from the first one.
    let (photo, child) = (root.join("photo.png"), root.join("child"));
    write(&child.join("other.png"), &[7; RED.len()]);
    fs::rename(&photo, child.join("old.png")).unwrap();
    fs::rename(child.join("other.png"), &photo).unwrap();
    until(&mut t, false);
    // It stays away for good, through further scans of the same row.
    std::thread::sleep(Duration::from_millis(200));
    t.rescan();
    for _ in 0..50 {
        assert!(!t.red());
        std::thread::sleep(Duration::from_millis(5));
        while let Ok(msg) = t.host.rx.try_recv() {
            t.app.route_message(&mut t.host, msg);
        }
    }
}
