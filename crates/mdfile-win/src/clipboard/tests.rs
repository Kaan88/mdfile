use super::*;
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

/// What every program on this pretend computer shares.
#[derive(Default)]
struct Shared {
    /// Who wrote the content, counted; 0 for another program.
    owner: u64,
    files: Option<(Vec<PathBuf>, Effect)>,
    text: Option<String>,
    refuse: Option<&'static str>,
    empties: bool,
    /// So often nobody can look whose content it is.
    too_busy: usize,
    /// How long a write takes.
    slow: Duration,
    /// Cuts that their source was told are done.
    reported: Vec<PathBuf>,
}

struct Fake {
    shared: Arc<Mutex<Shared>>,
    writes: u64,
}

impl Backend for Fake {
    type Cut = (u64, PathBuf);

    fn put(&mut self, content: Content<'_>) -> io::Result<()> {
        // As the real one: nothing is touched until the list is known to be good.
        let list = match &content {
            Content::Files { paths, .. } => hdrop::decode(&hdrop::encode(paths)?, |_| None)?,
            Content::Text(_) => vec![],
        };
        let slow = self.shared.lock().unwrap().slow;
        thread::sleep(slow);
        let mut shared = self.shared.lock().unwrap();
        if let Some(why) = shared.refuse {
            if shared.empties {
                shared.owner = 0;
                shared.files = None;
            }
            return Err(io::Error::other(why));
        }
        self.writes += 1;
        shared.owner = self.writes;
        (shared.files, shared.text) = match content {
            Content::Files { effect, .. } => (Some((list, effect)), None),
            Content::Text(text) => (None, Some(text.into())),
        };
        Ok(())
    }

    fn ours(&mut self) -> Option<bool> {
        let mut shared = self.shared.lock().unwrap();
        if shared.too_busy > 0 {
            shared.too_busy -= 1;
            return None;
        }
        Some(shared.owner == self.writes)
    }

    fn take(&mut self) -> io::Result<Option<Taken<Self::Cut>>> {
        let shared = self.shared.lock().unwrap();
        Ok(shared.files.clone().map(|(paths, effect)| Taken {
            cut: (effect == Effect::Move).then(|| (shared.owner, paths[0].clone())),
            paths,
            effect,
        }))
    }

    fn moved(&mut self, (owner, first): Self::Cut) {
        let mut shared = self.shared.lock().unwrap();
        shared.reported.push(first);
        if shared.owner == owner {
            shared.owner = 0;
            shared.files = None;
        }
    }

    fn wait(&mut self, bell: &Bell, limit: Option<Duration>) {
        bell.wait(limit);
    }
}

struct Rig {
    shared: Arc<Mutex<Shared>>,
    clipboard: Clipboard,
    woken: Arc<Mutex<usize>>,
}

impl Rig {
    fn new() -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let theirs = shared.clone();
        Self {
            shared,
            clipboard: Clipboard::with_backend(move || {
                Ok(Fake {
                    shared: theirs.clone(),
                    writes: 0,
                })
            }),
            woken: Default::default(),
        }
    }

    fn put(&mut self, effect: Effect, list: &'static [&'static str]) {
        let woken = self.woken.clone();
        self.clipboard
            .put_files(
                effect,
                || list.iter().map(PathBuf::from).collect(),
                move || *woken.lock().unwrap() += 1,
            )
            .unwrap();
    }

    fn read(&mut self) -> Option<Offer> {
        self.clipboard.read(|| {}).unwrap();
        match self.event() {
            Event::Read(offer) => offer.unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn event(&mut self) -> Event {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(event) = self.clipboard.poll() {
                return event;
            }
            assert!(Instant::now() < end, "no event");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn another_program_copies(&mut self, effect: Effect, path: &str) {
        let mut shared = self.shared.lock().unwrap();
        shared.owner = 0;
        shared.files = Some((vec![path.into()], effect));
        drop(shared);
        self.clipboard.worker.as_ref().unwrap().bell.ring();
    }

    fn quiet(&mut self) {
        // A finished read proves that everything before it was handled.
        self.read();
        assert!(self.clipboard.poll().is_none());
    }
}

#[test]
fn a_disabled_clipboard_starts_nothing() {
    let mut clipboard = Clipboard::default();
    let error = clipboard.read(|| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(clipboard.worker.is_none() && clipboard.poll().is_none());
}

#[test]
fn a_cut_is_marked_until_another_program_copies() {
    let mut rig = Rig::new();
    assert!(rig.clipboard.worker.is_none(), "no thread before a request");
    rig.put(Effect::Move, &[r"C:\a\one", r"C:\a\two"]);
    let Event::Wrote { effect, marks } = rig.event() else {
        panic!()
    };
    assert_eq!(effect, Effect::Move);
    if cfg!(windows) {
        assert!(marks.contains(Path::new(r"c:\A"), "two".as_ref()));
    }
    assert!(*rig.woken.lock().unwrap() > 0);
    rig.quiet();
    rig.another_program_copies(Effect::Copy, r"D:\x");
    assert!(matches!(rig.event(), Event::Lost));
    rig.quiet();
}

#[test]
fn a_clipboard_too_busy_to_look_at_is_looked_at_again() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &[r"C:\a"]);
    assert!(matches!(rig.event(), Event::Wrote { .. }));
    rig.quiet();
    // The one announcement of the other program's copy finds it busy, and so does the
    // second look. Nothing else wakes the worker after that.
    rig.shared.lock().unwrap().too_busy = 2;
    rig.another_program_copies(Effect::Copy, r"D:\x");
    assert!(matches!(rig.event(), Event::Lost));
    assert_eq!(rig.shared.lock().unwrap().too_busy, 0);
}

#[test]
fn closing_waits_for_the_last_copy_but_not_for_ever() {
    let mut rig = Rig::new();
    assert!(rig.clipboard.close(Duration::ZERO), "nothing was started");

    let mut rig = Rig::new();
    rig.shared.lock().unwrap().slow = Duration::from_millis(100);
    rig.put(Effect::Copy, &[r"C:\a"]);
    rig.put(Effect::Copy, &[r"C:\b"]);
    assert!(rig.clipboard.close(Duration::from_secs(10)));
    let last = rig.shared.lock().unwrap().files.clone();
    assert_eq!(last, Some((vec![r"C:\b".into()], Effect::Copy)));
    let error = rig.clipboard.read(|| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);

    let mut rig = Rig::new();
    rig.shared.lock().unwrap().slow = Duration::from_secs(2);
    rig.put(Effect::Copy, &[r"C:\a"]);
    let before = Instant::now();
    assert!(!rig.clipboard.close(Duration::from_millis(50)));
    assert!(before.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_failure_says_what_was_asked() {
    let mut rig = Rig::new();
    rig.shared.lock().unwrap().refuse = Some("in use");
    for wanted in [Some(Effect::Move), Some(Effect::Copy), None] {
        match wanted {
            Some(effect) => rig.put(effect, &[r"C:\a"]),
            None => rig.clipboard.put_text(|| "a".into(), || {}).unwrap(),
        }
        let Event::Failed { effect, .. } = rig.event() else {
            panic!()
        };
        assert_eq!(effect, wanted);
    }
}

#[test]
fn our_own_text_also_ends_the_cut() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &[r"C:\a"]);
    assert!(matches!(rig.event(), Event::Wrote { .. }));
    rig.clipboard.put_text(|| "words".into(), || {}).unwrap();
    assert!(matches!(rig.event(), Event::Lost));
    assert!(matches!(rig.event(), Event::WroteText));
    assert_eq!(rig.shared.lock().unwrap().text.as_deref(), Some("words"));
}

#[test]
fn a_refused_write_keeps_the_marks_only_while_the_files_are_there() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &[r"C:\a"]);
    rig.event();
    rig.shared.lock().unwrap().refuse = Some("in use");
    rig.put(Effect::Copy, &[r"C:\b"]);
    assert!(matches!(rig.event(), Event::Failed { .. }));
    rig.quiet();
    rig.shared.lock().unwrap().empties = true;
    rig.put(Effect::Copy, &[r"C:\b"]);
    assert!(matches!(rig.event(), Event::Failed { .. }));
    assert!(matches!(rig.event(), Event::Lost));
}

#[test]
fn a_selection_that_cannot_be_written_never_reaches_the_clipboard() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &["relative"]);
    assert!(matches!(rig.event(), Event::Failed { .. }));
    rig.put(Effect::Move, &[]);
    assert!(matches!(rig.event(), Event::Failed { .. }));
    assert_eq!(rig.read(), None);
}

#[test]
fn only_a_whole_move_is_reported_to_the_program_that_cut() {
    let mut rig = Rig::new();
    assert_eq!(rig.read(), None);
    rig.another_program_copies(Effect::Move, r"C:\theirs");
    let first = rig.read().unwrap();
    assert_eq!(first.effect, Effect::Move);
    assert_eq!(first.paths, [PathBuf::from(r"C:\theirs")]);
    rig.clipboard.finish(first.ticket, Pasted::Part);
    let again = rig.read().expect("a part leaves the cut on the clipboard");
    assert!(rig.shared.lock().unwrap().reported.is_empty());
    assert_ne!(again.ticket, first.ticket);
    rig.clipboard.finish(first.ticket, Pasted::All);
    rig.clipboard.finish(again.ticket, Pasted::All);
    assert_eq!(rig.read(), None);
    rig.clipboard.finish(again.ticket, Pasted::All);
    rig.quiet();
    assert_eq!(rig.shared.lock().unwrap().reported.len(), 1);
}

#[test]
fn finishing_an_old_cut_leaves_a_newer_copy_alone() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &[r"C:\a"]);
    rig.event();
    let cut = rig.read().unwrap();
    rig.put(Effect::Copy, &[r"C:\b"]);
    assert!(matches!(rig.event(), Event::Wrote { .. }));
    rig.clipboard.finish(cut.ticket, Pasted::All);
    assert_eq!(rig.read().unwrap().paths, [PathBuf::from(r"C:\b")]);
    assert!(rig.clipboard.poll().is_none());
}

#[test]
fn finishing_our_own_cut_ends_it() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &[r"C:\a"]);
    rig.event();
    let cut = rig.read().unwrap();
    rig.clipboard.finish(cut.ticket, Pasted::All);
    assert!(matches!(rig.event(), Event::Lost));
}

#[test]
fn a_clipboard_that_cannot_start_answers_and_is_tried_again() {
    let tries = Arc::new(Mutex::new(0));
    let count = tries.clone();
    let mut clipboard = Clipboard::with_backend(move || -> io::Result<Fake> {
        *count.lock().unwrap() += 1;
        Err(io::Error::other("no window"))
    });
    for expected in 1..3 {
        clipboard.read(|| {}).unwrap();
        while !matches!(clipboard.poll(), Some(Event::Read(Err(_)))) {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*tries.lock().unwrap(), expected);
    }
}

#[test]
fn a_worker_that_dies_gives_up_its_marks_and_is_replaced() {
    let mut rig = Rig::new();
    rig.put(Effect::Move, &[r"C:\a"]);
    rig.event();
    rig.clipboard
        .put_text(|| panic!("expected by this test"), || {})
        .unwrap();
    assert!(matches!(rig.event(), Event::Lost));
    assert!(rig.clipboard.worker.is_none());
    rig.put(Effect::Copy, &[r"C:\b"]);
    assert!(matches!(rig.event(), Event::Wrote { .. }));
}

/// Replaces what is on the clipboard, so it runs only where nobody is using it.
#[cfg(windows)]
#[test]
fn the_real_clipboard_carries_files_both_ways() {
    if std::env::var_os("MDFILE_TEST_CLIPBOARD").is_none() {
        println!("Skipping: MDFILE_TEST_CLIPBOARD is not set, and this replaces the clipboard");
        return;
    }
    let long = format!(r"C:\{}\ğüş 🎈.txt", vec!["klasör"; 60].join(r"\"));
    let list = vec![PathBuf::from(long), PathBuf::from(r"\\nas\share\b")];
    let mut clipboard = Clipboard::system();
    let next = |clipboard: &mut Clipboard| {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(event) = clipboard.poll() {
                return event;
            }
            assert!(Instant::now() < end, "no event");
            thread::sleep(Duration::from_millis(1));
        }
    };
    let put = list.clone();
    clipboard
        .put_files(Effect::Move, move || put, || {})
        .unwrap();
    assert!(matches!(next(&mut clipboard), Event::Wrote { .. }));
    clipboard.read(|| {}).unwrap();
    let Event::Read(Ok(Some(cut))) = next(&mut clipboard) else {
        panic!("our own cut is not on the clipboard")
    };
    assert_eq!((cut.paths, cut.effect), (list, Effect::Move));

    // A second window, as another program would.
    let mut other = Clipboard::system();
    other
        .put_files(Effect::Move, || vec![r"D:\x".into()], || {})
        .unwrap();
    assert!(matches!(next(&mut other), Event::Wrote { .. }));
    assert!(matches!(next(&mut clipboard), Event::Lost));
    clipboard.read(|| {}).unwrap();
    let Event::Read(Ok(Some(theirs))) = next(&mut clipboard) else {
        panic!("the other window's cut is not on the clipboard")
    };
    assert_eq!(theirs.paths, [PathBuf::from(r"D:\x")]);
    clipboard.finish(theirs.ticket, Pasted::All);
    assert!(matches!(next(&mut other), Event::Lost));
    clipboard.read(|| {}).unwrap();
    assert!(matches!(next(&mut clipboard), Event::Read(Ok(None))));
}
