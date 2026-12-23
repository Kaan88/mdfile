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
fn twenty_tabs_restore_in_order_without_loading_either_dead_share() {
    use crate::state::{WindowKey, WindowState};
    let tabs: Vec<_> = (0..20)
        .map(|i| match i {
            0 | 12 => TabDescriptor::Home,
            2 | 19 => TabDescriptor::Folder(tab()),
            _ => TabDescriptor::Folder(Tab {
                folder: FolderPath::new(
                    PathRoot::Drive('C'),
                    vec![format!("東京={i}%TEMP%🧭e\u{301}")],
                ),
                view: [View::Details, View::Tree, View::Grid][i % 3],
                sort: Sort {
                    column: [Column::Size, Column::Modified, Column::Name][i % 3],
                    descending: i % 2 != 0,
                },
            }),
        })
        .collect();
    let mut saved = TabSession::default();
    saved.set_tabs(&tabs, 7).unwrap();
    let restored = TabSession::decode(&saved.encode(), validate).unwrap();
    assert_eq!(restored.tabs(), tabs);
    assert_eq!(restored.active_index(), 7);
    let mut window = WindowState::new(WindowKey(42));
    window.restore_tabs(
        restored.tabs().iter().cloned(),
        restored.active_index(),
        None,
    );
    assert_eq!(window.tabs().len(), 20);
    assert!(window.tabs().iter().all(|t| !t.is_resident()));
    let (_, load) = window
        .take_listing_changes(std::time::Instant::now())
        .load
        .unwrap();
    assert_eq!(restored.snapshot().window.tab.as_ref(), Some(&load));
    assert_eq!(TabDescriptor::Folder(load), tabs[7]);
    assert_eq!(window.tabs().iter().filter(|t| t.is_resident()).count(), 1);
}

#[test]
fn trailing_nbsp_survives_strip_and_legacy_encoding() {
    let mut visit = tab();
    visit.folder = visit.folder.join_segment("100%\u{a0}");
    let folder = TabDescriptor::Folder(visit);
    let mut session = TabSession::default();
    for tabs in [vec![folder.clone()], vec![folder, TabDescriptor::Home]] {
        session.set_tabs(&tabs, 0).unwrap();
        let text = session.encode();
        assert!(text.contains("\\100%\u{a0}\n"));
        assert_eq!(TabSession::decode(&text, validate).unwrap().tabs(), tabs);
    }
}

#[test]
fn active_index_only_save_reopens_on_home_without_a_load() {
    use crate::state::{WindowKey, WindowState};
    let dir = Temp::new();
    let open = || Store::open(dir.file(), validate, BUDGET).unwrap();
    let tabs = [TabDescriptor::Folder(tab()), TabDescriptor::Home];
    let mut first = open();
    first.set_tabs(&tabs, 0).unwrap();
    first.shutdown(BUDGET).unwrap();
    let mut next = open();
    next.set_tabs(&tabs, 1).unwrap();
    next.shutdown(BUDGET).unwrap();
    let reopened = open();
    let saved = reopened.session();
    assert_eq!(saved.tabs(), tabs);
    assert_eq!(saved.active_index(), 1);
    let mut window = WindowState::new(WindowKey(7));
    window.restore_tabs(saved.tabs().iter().cloned(), saved.active_index(), None);
    assert!(
        window
            .take_listing_changes(std::time::Instant::now())
            .load
            .is_none()
    );
    assert!(window.tabs().iter().all(|tab| !tab.is_resident()));
    reopened.shutdown(BUDGET).unwrap();
}

#[test]
fn legacy_commit_replaces_even_a_matching_active_visit_and_preserves_settings() {
    let dir = Temp::new();
    let original = "[mdfile-v1]\nopen=window\n[window]\nplacement=\nview=details\nsort=modified:desc\nfolder=\\\\offline\\share\\%TEMP%=東京\n[end]\n";
    fs::write(dir.file(), original).unwrap();
    let mut first = Store::open(dir.file(), validate, BUDGET).unwrap();
    let folder = TabDescriptor::Folder(tab());
    assert_eq!(first.session().tabs(), std::slice::from_ref(&folder));
    assert_eq!(first.session().encode(), original);
    let tabs = [TabDescriptor::Home, folder.clone()];
    first.set_tabs(&tabs, 0).unwrap();
    assert_eq!(first.snapshot().window.start(None), Start::Default);
    first.set_placement(PLACE.into()).unwrap();
    first.shutdown(BUDGET).unwrap();

    let mut next = Store::open(dir.file(), validate, BUDGET).unwrap();
    assert_eq!(next.session().tabs(), tabs);
    assert_eq!(next.session().active_index(), 0);
    next.set_tabs(&tabs, 1).unwrap();
    next.set_committed(None).unwrap();
    assert_eq!(next.session().tabs(), tabs);
    assert_eq!(next.snapshot().window.start(None), Start::Restore(&tab()));
    next.set_committed(Some(tab())).unwrap();
    next.shutdown(BUDGET).unwrap();
    assert_eq!(
        fs::read_to_string(dir.file()).unwrap(),
        original.replace("placement=", &format!("placement={PLACE}"))
    );
}

#[test]
fn invalid_strips_leave_the_last_queued_snapshot_intact() {
    let dir = Temp::new();
    let mut store = Store::open(dir.file(), validate, BUDGET).unwrap();
    store.set_tabs(&[TabDescriptor::Home], 0).unwrap();
    let good = store.session().clone();
    let big = TabDescriptor::folder(FolderPath::new(
        PathRoot::Drive('C'),
        vec!["x".repeat(30_000)],
    ));
    let bad = TabDescriptor::folder(tab().folder.join_segment("..\nview=home"));
    for (tabs, active) in [
        (vec![], 0),
        (vec![TabDescriptor::Home], 1),
        (vec![TabDescriptor::Home; 257], 0),
        (vec![big; 2], 0),
        (vec![TabDescriptor::Folder(tab()), bad], 0),
    ] {
        assert_eq!(
            store.set_tabs(&tabs, active).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(store.session(), &good);
    }
    store.shutdown(BUDGET).unwrap();
    assert_eq!(fs::read_to_string(dir.file()).unwrap(), good.encode());
}

#[test]
fn reject_malformed_strips_as_a_unit() {
    let mut session = TabSession::default();
    session
        .set_tabs(&[TabDescriptor::Home, TabDescriptor::Folder(tab())], 1)
        .unwrap();
    let text = session.encode();
    for (n, _) in text.char_indices() {
        assert!(TabSession::decode(&text[..n], validate).is_none());
    }
    for (old, new) in [
        ("tabs=2", "tabs=0"),
        ("tabs=2", "tabs=1"),
        ("tabs=2", "tabs=3"),
        ("tabs=2", "tabs=18446744073709551616"),
        ("active=1", "active=2"),
        ("active=1", "active=01"),
        ("active=1", "active=+1"),
        ("active=1", "active=0\nactive=1"),
        ("view=home", "view=none"),
        ("view=home", "view=home\nid=1"),
        ("view=details", "view=unknown"),
        ("modified:desc", "kind:desc"),
        ("folder=", "folder=relative"),
    ] {
        assert!(
            TabSession::decode(&text.replace(old, new), validate).is_none(),
            "{new}"
        );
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
    let mut session = TabSession::default();
    session.snapshot.window.placement = Some(PLACE.into());
    session
        .set_tabs(&[TabDescriptor::Folder(tab())], 0)
        .unwrap();
    let text = session.encode();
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
        TabSession::default()
            .encode()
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
    let original = TabSession::default().encode();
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
    let expected = first.session().encode();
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
    let mut state = TabSession::default();
    state.install(
        vec![TabDescriptor::Folder(visit.clone())],
        BTreeMap::new(),
        0,
    );
    let decoded = TabSession::decode(&state.encode(), validate);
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
    fs::write(&target, TabSession::default().encode()).unwrap();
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
        Some(store.session())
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

fn split(active_right: bool, ratio: u16) -> SavedSplit {
    SavedSplit {
        other: TabDescriptor::Folder(tab()),
        active_right,
        ratio,
    }
}

#[test]
fn split_tabs_round_trip_and_only_they_need_the_third_form() {
    let tabs = [TabDescriptor::Home, TabDescriptor::Folder(tab())];
    let mut session = TabSession::default();
    session
        .set_split_tabs(&tabs, [(1, split(true, 333))].into(), 1)
        .unwrap();
    let text = session.encode();
    assert!(text.starts_with("[mdfile-v3]\n"));
    assert!(text.contains("split=none\n") && text.contains("split=right:333\n"));
    assert_eq!(TabSession::decode(&text, validate), Some(session.clone()));

    // One split tab alone is not a single visit.
    session
        .set_split_tabs(&tabs[1..], [(0, split(false, 500))].into(), 0)
        .unwrap();
    assert!(!session.fits_single_visit());
    let text = session.encode();
    assert_eq!(TabSession::decode(&text, validate), Some(session.clone()));

    session.set_tabs(&tabs, 1).unwrap();
    assert!(session.encode().starts_with("[mdfile-v2]\n"));
    session.set_tabs(&tabs[1..], 0).unwrap();
    assert!(session.encode().starts_with("[mdfile-v1]\n"));
}

#[test]
fn a_damaged_split_refuses_the_whole_session() {
    let mut session = TabSession::default();
    session
        .set_split_tabs(&[TabDescriptor::Home], [(0, split(true, 333))].into(), 0)
        .unwrap();
    let good = session.encode();
    for (from, to) in [
        ("split=right:333", "split=middle:333"),
        ("split=right:333", "split=right:0333"),
        ("split=right:333", "split=right:1001"),
        ("split=right:333", "split=right"),
        ("split=right:333", "split=none"),
        ("split=right:333\n", ""),
        ("[mdfile-v3]", "[mdfile-v2]"),
        ("folder=", "folder=relative"),
    ] {
        let bad = good.replacen(from, to, 1);
        assert_ne!(bad, good);
        assert_eq!(TabSession::decode(&bad, validate), None, "{to}");
    }
    let before = session.clone();
    for splits in [
        BTreeMap::from([(1, split(true, 500))]),
        BTreeMap::from([(0, split(true, 1001))]),
    ] {
        assert!(
            session
                .set_split_tabs(&[TabDescriptor::Home], splits, 0)
                .is_err()
        );
        assert_eq!(session, before);
    }
}

#[test]
fn a_store_saves_a_change_of_the_other_pane_alone() {
    let dir = Temp::new();
    let tabs = [TabDescriptor::Home];
    let mut store = Store::open(dir.file(), validate, BUDGET).unwrap();
    store
        .set_split_tabs(&tabs, [(0, split(true, 500))].into(), 0)
        .unwrap();
    store
        .set_split_tabs(&tabs, [(0, split(true, 700))].into(), 0)
        .unwrap();
    store.shutdown(BUDGET).unwrap();
    let store = Store::open(dir.file(), validate, BUDGET).unwrap();
    assert_eq!(store.session().splits()[&0].ratio, 700);
}
