//! Cut and copy through the real router and painter. Only the clipboard is a stand-in.
use super::palette::{f1, paint_all};
use super::*;
use crate::app::palette_ui::CommandId;
use mdfile_core::clipboard::Effect;
use mdfile_win::clipboard::{Backend, Bell, Clipboard, Content, Event as Answer, Taken};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
enum Board {
    Empty,
    Files(Effect, Vec<PathBuf>),
    Text(String),
    /// Another program's content.
    Theirs,
}

struct Fake {
    board: Arc<Mutex<Board>>,
    busy: Arc<Mutex<bool>>,
}

impl Backend for Fake {
    type Cut = ();
    fn put(&mut self, content: Content<'_>) -> io::Result<()> {
        if *self.busy.lock().unwrap() {
            return Err(io::Error::other("another program is using the clipboard"));
        }
        *self.board.lock().unwrap() = match content {
            Content::Files { paths, effect } => Board::Files(effect, paths.into()),
            Content::Text(text) => Board::Text(text.into()),
        };
        Ok(())
    }
    fn ours(&mut self) -> Option<bool> {
        Some(*self.board.lock().unwrap() != Board::Theirs)
    }
    fn take(&mut self) -> io::Result<Option<Taken<()>>> {
        Ok(None)
    }
    fn moved(&mut self, (): ()) {}
    fn wait(&mut self, bell: &Bell, limit: Option<Duration>) {
        bell.wait(limit);
    }
}

struct Rig {
    board: Arc<Mutex<Board>>,
    busy: Arc<Mutex<bool>>,
}

impl Rig {
    fn install(app: &mut MdfileApp) -> Self {
        let board = Arc::new(Mutex::new(Board::Empty));
        let busy = Arc::new(Mutex::new(false));
        let theirs = (board.clone(), busy.clone());
        app.clip.clipboard = Clipboard::with_backend(move || {
            Ok(Fake {
                board: theirs.0.clone(),
                busy: theirs.1.clone(),
            })
        });
        Self { board, busy }
    }

    fn board(&self) -> Board {
        self.board.lock().unwrap().clone()
    }

    /// The real one hears of it from Windows. Here the next request makes the worker look.
    fn another_program_copies(&self, app: &mut MdfileApp) {
        *self.board.lock().unwrap() = Board::Theirs;
        app.clip.clipboard.read(|| {}).unwrap();
    }
}

fn until(host: &mut Host, app: &mut MdfileApp, done: impl Fn(&MdfileApp) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done(app) {
        assert!(Instant::now() < end, "no answer from the clipboard");
        while let Ok(msg) = host.rx.try_recv() {
            app.route_message(host, msg);
        }
        app.route_message(host, Msg::Clipboard);
        std::thread::yield_now();
    }
}

fn chord(id: CommandId) -> Event {
    let chord = mdshared_ui::keys::parse(id.shortcut()).unwrap();
    key(chord.key, chord.mods)
}

fn has_cut(app: &MdfileApp) -> bool {
    app.clip.clip.cut().is_some()
}

fn start(label: &str) -> (Fixture, MdfileApp, Host, Rig, mpsc::Receiver<PathBuf>) {
    let (fixture, mut app, rx, base, _) = isolated(label);
    let calls = fake(&mut app);
    let rig = Rig::install(&mut app);
    for name in ["alpha", "beta"] {
        fs::write(fixture.0.join(name), []).unwrap();
    }
    app.begin_navigation(folder(base), None, Instant::now());
    finish(&mut app, &rx);
    let mut host = Host::new(&mut app);
    host.paint_rows(&mut app);
    (fixture, app, host, rig, calls)
}

fn shot(host: &mut Host, app: &mut MdfileApp) -> Vec<u8> {
    let (w, h) = (host.size.0 as u32, host.size.1 as u32);
    let mut image = mdshared_text::Bitmap::new(w, h);
    let mut p = Painter::new(&mut image, &mut host.gfx, 1.);
    app.draw_content(&mut p, host.size, true, Instant::now());
    image.pixels
}

/// The box around every pixel that differs: left, top, right, bottom.
fn changed(a: &[u8], b: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let mut found: Option<(usize, usize, usize, usize)> = None;
    for (i, _) in a
        .chunks(4)
        .zip(b.chunks(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
    {
        let (x, y) = (i % 1280, i / 1280);
        let (l, t, r, b) = found.unwrap_or((x, y, x, y));
        found = Some((l.min(x), t.min(y), r.max(x), b.max(y)));
    }
    found
}

#[test]
fn a_cut_row_is_dimmed_in_every_view_until_the_clipboard_moves_on() {
    for (view, digit) in [(View::Details, '1'), (View::Grid, '2'), (View::Tree, '3')] {
        let (fixture, mut app, mut host, rig, calls) = start(&format!("cut-{view:?}"));
        host.click(&mut app, 1, 1);
        host.event(
            &mut app,
            key(
                KeyName::Char(digit),
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Mods::default()
                },
            ),
        );
        host.paint_rows(&mut app);
        let before = shot(&mut host, &mut app);
        host.event(&mut app, chord(CommandId::Cut));
        until(&mut host, &mut app, has_cut);
        assert_eq!(
            rig.board(),
            Board::Files(Effect::Move, vec![fixture.0.join("alpha")])
        );
        let after = shot(&mut host, &mut app);
        let (left, top, right, bottom) = changed(&before, &after).expect("nothing was dimmed");
        if view == View::Grid {
            assert!(right - left < 140 && bottom - top < 160, "one cell only");
        } else {
            // Icon and name, not the date, the type or another row.
            assert!(top >= 144 && bottom < 172, "{top}..{bottom}");
            assert!(right - left < 100, "{left}..{right}");
        }

        rig.another_program_copies(&mut app);
        until(&mut host, &mut app, |app| !has_cut(app));
        assert_eq!(changed(&before, &shot(&mut host, &mut app)), None);

        // A copy shades nothing.
        host.event(&mut app, chord(CommandId::Copy));
        until(&mut host, &mut app, |_| {
            matches!(rig.board(), Board::Files(Effect::Copy, _))
        });
        app.route_message(&mut host, Msg::Clipboard);
        assert_eq!(changed(&before, &shot(&mut host, &mut app)), None);
        no_launch(app, calls);
    }
}

#[test]
fn paths_and_names_are_copied_as_text() {
    let (fixture, mut app, mut host, rig, calls) = start("copy-path");
    host.event(&mut app, chord(CommandId::SelectAll));
    host.event(&mut app, chord(CommandId::CopyPath));
    until(&mut host, &mut app, |_| rig.board() != Board::Empty);
    let quoted: Vec<_> = ["child", "alpha", "beta"]
        .map(|name| format!("\"{}\"", fixture.0.join(name).display()))
        .into();
    assert_eq!(rig.board(), Board::Text(quoted.join("\r\n")));
    app.take_selection(&mut host, crate::app::clip::Take::Names);
    until(&mut host, &mut app, |_| {
        rig.board() == Board::Text("child\r\nalpha\r\nbeta".into())
    });
    no_launch(app, calls);
}

#[test]
fn a_text_field_and_the_sidebar_keep_their_own_keys() {
    let (_fixture, mut app, mut host, rig, calls) = start("copy-focus");
    host.click(&mut app, 1, 1);
    let quiet = |app: &mut MdfileApp, host: &mut Host| {
        for id in [CommandId::Cut, CommandId::Copy, CommandId::CopyPath] {
            host.event(app, chord(id));
        }
        // Once a read is answered, everything asked before it is done.
        app.clip.clipboard.read(|| {}).unwrap();
        loop {
            match app.clip.clipboard.poll() {
                Some(Answer::Read(_)) => break,
                Some(other) => panic!("{other:?}"),
                None => std::thread::yield_now(),
            }
        }
        assert_eq!(rig.board(), Board::Empty);
        assert_eq!(app.toast, None);
    };
    host.edit_address(&mut app);
    quiet(&mut app, &mut host);
    host.event(&mut app, key(KeyName::Escape, Mods::default()));
    host.paint_rows(&mut app);
    while !app.sidebar.has_focus() {
        host.event(&mut app, key(KeyName::F(6), Mods::default()));
    }
    quiet(&mut app, &mut host);
    while app.region() != Region::Rows {
        host.event(&mut app, key(KeyName::F(6), Mods::default()));
    }
    host.event(&mut app, chord(CommandId::Copy));
    until(&mut host, &mut app, |_| rig.board() != Board::Empty);
    no_launch(app, calls);
}

#[test]
fn nothing_selected_copies_nothing_and_leaves_the_clipboard_alone() {
    let (_fixture, mut app, mut host, rig, calls) = start("copy-none");
    host.event(&mut app, chord(CommandId::Cut));
    assert_eq!((rig.board(), app.toast.as_deref()), (Board::Empty, None));
    host.event(&mut app, f1());
    for id in [
        CommandId::Cut,
        CommandId::Copy,
        CommandId::CopyPath,
        CommandId::CopyName,
    ] {
        assert!(app.commands.listed_ids().contains(&(id as u32)));
        assert_eq!(app.command_availability(id), Err("nothing selected"));
    }
    no_launch(app, calls);
}

#[test]
fn a_busy_clipboard_or_a_folder_still_loading_says_that_nothing_was_copied() {
    let (_fixture, mut app, mut host, rig, calls) = start("copy-busy");
    host.click(&mut app, 1, 1);
    host.event(&mut app, chord(CommandId::Cut));
    until(&mut host, &mut app, has_cut);
    *rig.busy.lock().unwrap() = true;
    host.event(&mut app, chord(CommandId::Copy));
    until(&mut host, &mut app, |app| app.toast.is_some());
    assert_eq!(
        app.toast.as_deref(),
        Some("Could not copy: another program is using the clipboard")
    );
    assert!(has_cut(&app), "the cut is still what a paste would bring");
    app.toast = None;
    host.event(&mut app, chord(CommandId::Cut));
    until(&mut host, &mut app, |app| app.toast.is_some());
    assert_eq!(
        app.toast.as_deref(),
        Some("Could not cut: another program is using the clipboard")
    );

    app.toast = None;
    *rig.busy.lock().unwrap() = false;
    let before = rig.board();
    // New rows are on their way, and the selection is still that of the old ones.
    let release = app.details.pause_worker();
    app.details.queue_current_selection();
    assert_eq!(app.selection_ready(), Err("folder is loading"));
    host.event(&mut app, chord(CommandId::Copy));
    assert_eq!(
        app.toast.as_deref(),
        Some("Could not copy: folder is loading")
    );
    release.send(()).unwrap();
    assert_eq!(rig.board(), before);
    paint_all(&mut app, &mut host);
    no_launch(app, calls);
}
