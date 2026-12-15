//! Small, versioned task 11 state. Task 13 can import it into process settings.
use super::{Volume, cached_drives};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub hidden: bool,
    pub pinned_closed: bool,
    pub drives_closed: bool,
}

impl Preferences {
    // Replay only controls the user actually changed while the read was pending.
    fn merge(self, before: Self, after: Self) -> Self {
        let apply = |stored, old, new| if old == new { stored } else { new };
        Self {
            hidden: apply(self.hidden, before.hidden, after.hidden),
            pinned_closed: apply(
                self.pinned_closed,
                before.pinned_closed,
                after.pinned_closed,
            ),
            drives_closed: apply(
                self.drives_closed,
                before.drives_closed,
                after.drives_closed,
            ),
        }
    }
    fn read(path: &Path) -> Option<Self> {
        let mut bytes = [0; 6];
        std::fs::File::open(path)
            .ok()?
            .read_exact(&mut bytes)
            .ok()?;
        let [
            b'1',
            b':',
            hidden @ b'0'..=b'1',
            pinned @ b'0'..=b'1',
            drives @ b'0'..=b'1',
            b'\n',
        ] = bytes
        else {
            return None;
        };
        Some(Self {
            hidden: hidden == b'1',
            pinned_closed: pinned == b'1',
            drives_closed: drives == b'1',
        })
    }

    fn save(self, path: &Path) -> std::io::Result<()> {
        let text = format!(
            "1:{}{}{}\n",
            self.hidden as u8, self.pinned_closed as u8, self.drives_closed as u8
        );
        mdshared_app::settings::write_atomic(path, &text)
    }
}

#[derive(Default)]
struct Writer {
    pending: Option<Preferences>,
    visible: Preferences,
    touched: Preferences,
    restored: Option<(Preferences, Vec<Volume>)>,
    pending_cache: Option<Vec<Volume>>,
    active: bool,
    done: Option<mpsc::Receiver<()>>,
}

/// Optional storage, injected by main. Tests and in-memory windows default to no files.
#[derive(Clone, Default)]
pub struct SidebarStore {
    dir: Option<PathBuf>,
    writer: Arc<Mutex<Writer>>,
    #[cfg(test)]
    cache_io: Option<Arc<CacheIo>>,
}

#[cfg(test)]
type CacheIo = dyn Fn(&Path, &[Volume]) -> std::io::Result<()> + Send + Sync;

impl SidebarStore {
    /// Startup permits only the app's local settings and cache. Decline relative paths,
    /// UNC paths and device namespaces without doing a drive query on the UI thread.
    pub fn local() -> Self {
        use std::path::{Component, Prefix};
        if !cfg!(windows) || std::env::var_os("MDFILE_NO_STATE").is_some() {
            return Self::default();
        }
        let Some(dir) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
            return Self::default();
        };
        if dir.is_absolute()
            && let Some(Component::Prefix(p)) = dir.components().next()
            && matches!(p.kind(), Prefix::Disk(_))
        {
            Self::new(dir.join("mdfile"))
        } else {
            Self::default()
        }
    }

    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir: Some(dir),
            ..Self::default()
        }
    }

    pub fn cache_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|p| p.join("volumes.ini"))
    }

    fn load(&self) -> (Preferences, Vec<Volume>) {
        let prefs = self
            .dir
            .as_ref()
            .and_then(|dir| Preferences::read(&dir.join("sidebar.state")))
            .unwrap_or_default();
        let rows = self
            .cache_path()
            .map_or_else(Vec::new, |path| cached_drives(&path));
        (prefs, rows)
    }

    /// Start only after presentation. A drive-letter prefix does not prove locality.
    pub fn start(&self, wake: impl FnOnce() + Send + 'static) {
        let store = self.clone();
        self.launch(Some(Box::new(move || store.load())), wake);
    }

    pub fn take(&self) -> Option<(Preferences, Vec<Volume>)> {
        let mut state = self.writer.lock().unwrap();
        let loaded = state.restored.take()?;
        state.visible = loaded.0;
        Some(loaded)
    }

    pub fn save(&self, prefs: Preferences) {
        if self.dir.is_none() {
            return;
        }
        let mut writer = self.writer.lock().unwrap();
        let before = writer.visible;
        writer.touched.hidden |= before.hidden != prefs.hidden;
        writer.touched.pinned_closed |= before.pinned_closed != prefs.pinned_closed;
        writer.touched.drives_closed |= before.drives_closed != prefs.drives_closed;
        writer.visible = prefs;
        let mut value = prefs;
        if let Some((loaded, _)) = &mut writer.restored {
            *loaded = loaded.merge(before, prefs);
            value = *loaded;
        }
        writer.pending = Some(value);
        drop(writer);
        self.launch(None, || {});
    }

    pub(super) fn save_cache(&self, rows: &[Volume]) {
        if self.dir.is_none() {
            return;
        }
        self.writer.lock().unwrap().pending_cache = Some(rows.to_vec());
        self.launch(None, || {});
    }

    /// At most one storage worker, one replacement of each kind. A hung read or
    /// rename never blocks the volume watcher, host input or a later edit.
    fn launch(&self, load: Option<Loader>, wake: impl FnOnce() + Send + 'static) {
        let Some(dir) = self.dir.clone() else { return };
        let mut writer = self.writer.lock().unwrap();
        if writer.active {
            return;
        }
        let shared = self.writer.clone();
        #[cfg(test)]
        let injected = self.cache_io.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        match thread::Builder::new()
            .name("sidebar-storage".into())
            .spawn(move || {
                if let Some(load) = load {
                    let (mut prefs, rows) = load();
                    let mut state = shared.lock().unwrap();
                    if let Some(edit) = state.pending {
                        let mask = state.touched;
                        if mask.hidden {
                            prefs.hidden = edit.hidden
                        }
                        if mask.pinned_closed {
                            prefs.pinned_closed = edit.pinned_closed
                        }
                        if mask.drives_closed {
                            prefs.drives_closed = edit.drives_closed
                        }
                        state.pending = Some(prefs);
                    }
                    state.restored = Some((prefs, rows));
                    drop(state);
                    wake();
                }
                loop {
                    let (prefs, cache) = {
                        let mut state = shared.lock().unwrap();
                        if state.pending.is_none() && state.pending_cache.is_none() {
                            state.active = false;
                            break;
                        }
                        (state.pending.take(), state.pending_cache.take())
                    };
                    if let Some(prefs) = prefs
                        && let Err(e) = prefs.save(&dir.join("sidebar.state"))
                    {
                        eprintln!("mdfile: cannot save sidebar state: {e}");
                    }
                    if let Some(rows) = cache {
                        let path = dir.join("volumes.ini");
                        let write = || {
                            #[cfg(test)]
                            if let Some(io) = &injected {
                                return io(&path, &rows);
                            }
                            mdshared_app::volumes::write_cache(&path, &rows)
                        };
                        // Keep ownership of the failed snapshot until it commits,
                        // is superseded, or exhausts the worker's retry budget.
                        let mut delays = [25, 50, 100].into_iter();
                        while let Err(e) = write() {
                            let Some(ms) = delays.next() else {
                                eprintln!("mdfile: cannot save volume cache: {e}");
                                break;
                            };
                            thread::sleep(Duration::from_millis(ms));
                            if shared.lock().unwrap().pending_cache.is_some() {
                                break;
                            }
                        }
                    }
                }
                let _ = tx.send(());
            }) {
            Ok(_) => {
                writer.active = true;
                writer.done = Some(rx);
            }
            Err(e) => eprintln!("mdfile: cannot start sidebar writer: {e}"),
        }
    }

    /// Only after the window loop has returned.
    pub fn finish(&self) {
        self.wait(Duration::from_millis(150));
    }

    fn wait(&self, limit: Duration) -> bool {
        let rx = self.writer.lock().unwrap().done.take();
        if let Some(done) = rx
            && done.recv_timeout(limit).is_err()
        {
            self.writer.lock().unwrap().done.get_or_insert(done);
            return false;
        }
        true
    }
}

type Loader = Box<dyn FnOnce() -> (Preferences, Vec<Volume>) + Send>;

#[test]
fn storage_worker_retries_failed_commit_and_stops_after_budget() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for failures in [1, usize::MAX] {
        let dir = std::env::temp_dir().join(format!(
            "mdfile-cache-retry-{}-{failures}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut store = SidebarStore::new(dir.clone());
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        store.cache_io = Some(Arc::new(move |path, rows| {
            if count.fetch_add(1, Ordering::SeqCst) < failures {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            mdshared_app::volumes::write_cache(path, rows)
        }));
        store.save_cache(&[Volume::fast(r"D:\".into(), super::Kind::Fixed)]);
        assert!(store.wait(Duration::from_secs(3)));
        let result = store.load().1;
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            if failures == 1 { 2 } else { 4 }
        );
        assert_eq!(result.len(), usize::from(failures == 1));
    }
}

#[test]
fn blocked_load_neither_blocks_shutdown_nor_overwrites_intervening_edits() {
    let dir = std::env::temp_dir().join(format!("sidebar-delayed-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let store = SidebarStore::new(dir.clone());
    let (release, blocked) = mpsc::channel();
    let (signal, ready) = mpsc::channel();
    store.launch(
        Some(Box::new(move || {
            blocked.recv().unwrap();
            (
                Preferences {
                    hidden: true,
                    pinned_closed: true,
                    drives_closed: true,
                },
                vec![Volume::fast(r"D:\".into(), super::Kind::Fixed)],
            )
        })),
        move || signal.send(()).unwrap(),
    );
    store.save(Preferences {
        hidden: true,
        ..Preferences::default()
    });
    store.save(Preferences::default());
    assert!(store.take().is_none());
    assert!(!store.wait(Duration::ZERO));
    release.send(()).unwrap();
    ready.recv_timeout(Duration::from_secs(3)).unwrap();
    store.save(Preferences {
        drives_closed: true,
        ..Preferences::default()
    });
    let (prefs, cache) = store.take().unwrap();
    assert!(!prefs.hidden && prefs.pinned_closed && prefs.drives_closed);
    assert_eq!(cache[0].letter, Some('D'));
    assert!(store.wait(Duration::from_secs(3)));
    assert_eq!(store.load().0, prefs);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn isolated_round_trip_and_corrupt_files() {
    let dir = std::env::temp_dir().join(format!(
        "mdfile-sidebar-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&dir).unwrap();
    let store = SidebarStore::new(dir.clone());
    let prefs = Preferences {
        hidden: true,
        pinned_closed: true,
        drives_closed: false,
    };
    store.save(Preferences::default());
    store.save(prefs);
    store.finish();
    let path = store.cache_path().unwrap();
    mdshared_app::volumes::write_cache(&path, &[Volume::fast(r"C:\".into(), super::Kind::Fixed)])
        .unwrap();
    let (restored, rows) = store.load();
    assert_eq!(restored, prefs);
    assert_eq!(rows[0].letter, Some('C'));
    std::fs::write(dir.join("sidebar.state"), b"1:221\n").unwrap();
    std::fs::write(path, vec![0; mdshared_app::volumes::MAX_CACHE_BYTES + 1]).unwrap();
    assert_eq!(store.load(), (Preferences::default(), vec![]));
    std::fs::remove_dir_all(dir).unwrap();
}
