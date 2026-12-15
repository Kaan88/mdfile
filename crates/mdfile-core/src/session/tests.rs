use super::*;
use crate::{listing::Column, location::PathRoot};
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

const BUDGET: Duration = Duration::from_secs(5);
const PLACE: &str = "mock=normal;monitor=2";

fn validate(value: &str) -> bool {
    value == PLACE
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "mdfile-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self) -> PathBuf {
        self.0.join("settings.ini")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn tab() -> Tab {
    Tab {
        folder: FolderPath::new(
            PathRoot::unc("offline", "share"),
            vec!["%TEMP%=東京".into()],
        ),
        view: View::Details,
        sort: Sort {
            column: Column::Modified,
            descending: true,
        },
    }
}

#[test]
fn rejected_deep_visit_never_reaches_the_writer_even_on_clean_shutdown() {
    let mut store = Store::spawn(
        PathBuf::new(),
        validate,
        BUDGET,
        |_| Ok(None),
        |_, _| panic!("rejected visit must not be saved"),
    )
    .unwrap();
    let mut visit = tab();
    visit.folder = FolderPath::new(PathRoot::unc("offline", "share"), vec!["x".into(); 257]);
    let error = store.set_committed(Some(visit)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(store.snapshot().window.tab.is_none());
    store.shutdown(BUDGET).unwrap();
}

#[test]
fn edits_preserve_other_owners_and_last_committed_folder() {
    let dir = Temp::new();
    let mut first = Store::open(dir.file(), validate, BUDGET).unwrap();
    assert_eq!(first.snapshot().window.start(None), Start::Default);
    first.set_committed(Some(tab())).unwrap();
    first.shutdown(BUDGET).unwrap();
    let mut next = Store::open(dir.file(), validate, BUDGET).unwrap();
    let prefs = Preferences {
        open_in: OpenIn::NewWindow,
    };
    next.set_preferences(prefs).unwrap();
    next.set_placement(PLACE.into()).unwrap();
    next.set_committed(None).unwrap();
    assert!(next.set_placement("bad".into()).is_err());
    let mut bad = tab();
    bad.folder = bad.folder.join_segment("..");
    assert!(next.set_committed(Some(bad)).is_err());
    next.shutdown(BUDGET).unwrap();
    let restored = Store::open(dir.file(), validate, BUDGET).unwrap();
    let state = restored.snapshot();
    assert_eq!(state.preferences, prefs);
    assert_eq!(state.window.placement.as_deref(), Some(PLACE));
    assert_eq!(state.window.start(None), Start::Restore(&tab()));
    let arg = Path::new("");
    assert_eq!(state.window.start(Some(arg)), Start::Explicit(arg));
    restored.shutdown(BUDGET).unwrap();
}

#[test]
fn reject_every_truncation_and_non_folder_or_unknown_records() {
    let text = codec::encode(&Snapshot {
        window: WindowSession {
            placement: Some(PLACE.into()),
            tab: Some(tab()),
        },
        ..Snapshot::default()
    });
    for (n, _) in text.char_indices() {
        assert!(codec::decode(&text[..n], validate).is_none());
    }
    for bad in [
        text.replace("v1", "v2"),
        text.replace(PLACE, "broken"),
        text.replace("details", "grid"),
        text.replace("modified", "kind"),
        text.replace("open=tab", "open=tab\nopen=window"),
        text.replace("folder=", "folder=relative"),
        text.replace(&tab().folder.to_path_string(), "file:///C:/test"),
        text.replace(&tab().folder.to_path_string(), r"\\.\pipe\test"),
        text.replace(
            &tab().folder.to_path_string(),
            &format!("C:\\{}", "a\\".repeat(300)),
        ),
        format!("{text}\n"),
    ] {
        assert!(codec::decode(&bad, validate).is_none(), "{bad}");
    }
}

#[test]
fn unreadable_or_invalid_state_never_yields_a_writer() {
    let dir = Temp::new();
    for bytes in [
        vec![],
        vec![0xff],
        vec![b'x'; codec::MAX_BYTES + 1],
        codec::encode(&Snapshot::default())
            .replace("v1", "v9")
            .into_bytes(),
    ] {
        fs::write(dir.file(), &bytes).unwrap();
        assert!(Store::open(dir.file(), validate, BUDGET).is_err());
        assert_eq!(fs::read(dir.file()).unwrap(), bytes);
    }
    let result = Store::spawn(
        dir.file(),
        validate,
        BUDGET,
        |_| Err(io::ErrorKind::PermissionDenied.into()),
        |_, _| panic!(),
    );
    assert_eq!(
        result.err().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn external_change_after_load_stops_writer() {
    let dir = Temp::new();
    let mut store = Store::open(dir.file(), validate, BUDGET).unwrap();
    fs::write(dir.file(), "newer version").unwrap();
    store.set_committed(Some(tab())).unwrap();
    assert!(store.shutdown(BUDGET).is_err());
    assert_eq!(fs::read_to_string(dir.file()).unwrap(), "newer version");
}

#[test]
fn cooperating_writers_exclude_each_other_from_reread_through_replace() {
    let dir = Temp::new();
    let original = codec::encode(&Snapshot::default());
    fs::write(dir.file(), &original).unwrap();
    let (paused, checked) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    let reads = AtomicUsize::new(0);
    let mut first = Store::spawn(
        dir.file(),
        validate,
        BUDGET,
        move |path| {
            let bytes = fs::read_to_string(path)?;
            if reads.fetch_add(1, Ordering::Relaxed) == 1 {
                paused.send(()).unwrap();
                gate.recv_timeout(BUDGET).unwrap();
            }
            Ok(Some(bytes))
        },
        mdshared_app::settings::write_atomic,
    )
    .unwrap();
    let mut stale = Store::open(dir.file(), validate, BUDGET).unwrap();
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    first.set_placement(PLACE.into()).unwrap();
    checked.recv_timeout(BUDGET).unwrap();
    // Startup is read-only even while the exclusive writer lock is held.
    let mut contender = Store::open(dir.file(), validate, BUDGET).unwrap();
    contender.set_committed(Some(tab())).unwrap();
    let result = contender.shutdown(BUDGET);
    let during = fs::read_to_string(dir.file()).unwrap();
    resume.send(()).unwrap();
    let expected = codec::encode(first.snapshot());
    first.shutdown(BUDGET).unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(during, original);
    stale.set_committed(Some(tab())).unwrap();
    assert!(stale.shutdown(BUDGET).is_err());
    assert_eq!(fs::read_to_string(dir.file()).unwrap(), expected);
}

#[cfg(windows)]
#[test]
fn windows_refuses_posix_folder_on_read_and_save() {
    let dir = Temp::new();
    let mut store = Store::open(dir.file(), validate, BUDGET).unwrap();
    let mut visit = tab();
    visit.folder = FolderPath::new(PathRoot::Posix, vec!["Users".into(), "example".into()]);
    let mut state = Snapshot::default();
    state.window.tab = Some(visit.clone());
    let decoded = codec::decode(&codec::encode(&state), validate);
    let save = store.set_committed(Some(visit));
    store.shutdown(BUDGET).unwrap();
    assert_eq!((decoded.is_none(), save.is_err()), (true, true));
    assert!(!dir.file().exists());
}

#[cfg(any(unix, windows))]
#[test]
fn refuse_dangling_and_readable_settings_links_even_after_startup() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    let dir = Temp::new();
    let target = dir.0.join("target");
    let mut store = Store::open(dir.file(), validate, BUDGET).unwrap();
    let linked = symlink(&target, dir.file());
    #[cfg(windows)]
    if linked
        .as_ref()
        .is_err_and(|e| e.raw_os_error() == Some(1314))
    {
        eprintln!("Skipping link fixture: Windows symlink privilege unavailable");
        return;
    }
    linked.unwrap();
    assert!(Store::open(dir.file(), validate, BUDGET).is_err());
    store.set_committed(Some(tab())).unwrap();
    assert!(store.shutdown(BUDGET).is_err());
    assert_eq!(fs::read_link(dir.file()).unwrap(), target);
    fs::write(&target, codec::encode(&Snapshot::default())).unwrap();
    assert!(Store::open(dir.file(), validate, BUDGET).is_err());
    fs::remove_file(dir.file()).unwrap();
    fs::remove_file(dir.0.join("settings.ini.lock")).unwrap();
    let missing = dir.0.join("missing");
    symlink(&missing, dir.0.join("settings.ini.lock")).unwrap();
    let mut store = Store::open(dir.file(), validate, BUDGET).unwrap();
    store.set_committed(Some(tab())).unwrap();
    assert!(store.shutdown(BUDGET).is_err());
    assert!(!missing.exists());
    assert!(!dir.file().exists());
}

#[test]
fn slow_save_keeps_only_last_pending_snapshot() {
    let dir = Temp::new();
    let (sent, writes) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let mut store = Store::spawn(
        dir.file(),
        validate,
        BUDGET,
        |p| match fs::read_to_string(p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            other => other.map(Some),
        },
        move |p, text| {
            sent.send(text.to_owned()).unwrap();
            gate.recv_timeout(BUDGET).unwrap();
            fs::write(p, text)
        },
    )
    .unwrap();
    store.set_placement(PLACE.into()).unwrap();
    writes.recv_timeout(BUDGET).unwrap();
    for i in 0..500 {
        let mut visit = tab();
        visit.folder = visit.folder.join_segment(i.to_string());
        store.set_committed(Some(visit)).unwrap();
    }
    release.send(()).unwrap();
    let last = writes.recv_timeout(BUDGET).unwrap();
    assert_eq!(
        codec::decode(&last, validate).as_ref(),
        Some(store.snapshot())
    );
    release.send(()).unwrap();
    store.shutdown(BUDGET).unwrap();
    assert!(writes.try_recv().is_err());
}

#[test]
fn stalled_read_and_shutdown_do_not_join_the_worker() {
    let dir = Temp::new();
    let (release, gate) = mpsc::channel();
    let result = Store::spawn(
        dir.file(),
        validate,
        Duration::ZERO,
        move |_| {
            gate.recv_timeout(BUDGET).unwrap();
            Ok(None)
        },
        |_, _| panic!(),
    );
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
    release.send(()).unwrap();

    let (release, gate) = mpsc::channel();
    let (sent, started) = mpsc::channel();
    let mut store = Store::spawn(
        dir.file(),
        validate,
        BUDGET,
        |_| Ok(None),
        move |_, _| {
            sent.send(()).unwrap();
            gate.recv_timeout(BUDGET).unwrap();
            Ok(())
        },
    )
    .unwrap();
    store.set_committed(Some(tab())).unwrap();
    started.recv_timeout(BUDGET).unwrap();
    assert_eq!(
        store.shutdown(Duration::ZERO).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    release.send(()).unwrap();
}
