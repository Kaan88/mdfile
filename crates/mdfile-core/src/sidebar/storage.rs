//! Small, versioned task 11 state. Task 13 can import it into process settings.
use super::{Volume, cached_drives};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub hidden: bool,
    pub pinned_closed: bool,
    pub drives_closed: bool,
}

impl Preferences {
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
    active: bool,
    handle: Option<JoinHandle<()>>,
}

/// Optional storage, injected by main. Tests and in-memory windows default to no files.
#[derive(Clone, Default)]
pub struct SidebarStore {
    dir: Option<PathBuf>,
    writer: Arc<Mutex<Writer>>,
}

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

    pub fn load(&self) -> (Preferences, Vec<Volume>) {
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

    /// One writer at a time, one pending replacement. No filesystem work under the lock.
    pub fn save(&self, prefs: Preferences) {
        let Some(dir) = &self.dir else { return };
        let path = dir.join("sidebar.state");
        let mut writer = self.writer.lock().unwrap();
        writer.pending = Some(prefs);
        if writer.active {
            return;
        }
        let shared = self.writer.clone();
        match thread::Builder::new()
            .name("sidebar-save".into())
            .spawn(move || {
                loop {
                    let value = {
                        let mut state = shared.lock().unwrap();
                        let Some(value) = state.pending.take() else {
                            state.active = false;
                            break;
                        };
                        value
                    };
                    if let Err(e) = value.save(&path) {
                        eprintln!("mdfile: cannot save sidebar state: {e}");
                    }
                }
            }) {
            Ok(handle) => {
                writer.active = true;
                writer.handle = Some(handle);
            }
            Err(e) => eprintln!("mdfile: cannot start sidebar writer: {e}"),
        }
    }

    /// Only after the window loop has returned.
    pub fn finish(&self) {
        let handle = self.writer.lock().unwrap().handle.take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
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
