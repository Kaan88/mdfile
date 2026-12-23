use super::{Preferences, SavedSplit, Snapshot, Tab, TabSession, codec};
use crate::state::TabDescriptor;
use mdshared_app::settings;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::Duration,
};

/// Only an absent directory entry counts as first run. In particular, a
/// dangling symlink can report NotFound when opened through its target.
fn regular_entry(path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ErrorKind::InvalidData.into());
        }
    }
    if !metadata.is_file() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(true)
}

fn read(path: &Path) -> io::Result<Option<String>> {
    if !regular_entry(path)? {
        return Ok(None);
    }
    let file = File::open(path)?;
    let mut text = String::new();
    file.take(codec::MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > codec::MAX_BYTES {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Some(text))
}

/// Lock a stable sibling: the settings file itself is replaced by rename.
/// Never unlink the lock file; other writers may already have it open.
fn lock_writer(path: &Path) -> io::Result<File> {
    let mut name = path.file_name().ok_or(ErrorKind::InvalidInput)?.to_owned();
    name.push(".lock");
    let sibling = path.with_file_name(name);
    fs::create_dir_all(sibling.parent().ok_or(ErrorKind::InvalidInput)?)?;
    regular_entry(&sibling)?;
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(sibling)?;
    file.try_lock()?;
    Ok(file)
}

// A breadcrumb only: no other worker data is published through this byte.
#[derive(Clone, Default)]
struct OpenTrace(Option<Arc<AtomicU8>>);

impl OpenTrace {
    const READING: u8 = 1;
    const DECODING: u8 = 2;
    const SENDING: u8 = 3;

    fn new(enabled: bool) -> Self {
        Self(enabled.then(|| Arc::new(AtomicU8::new(0))))
    }

    fn mark(&self, phase: u8) {
        if let Some(last) = &self.0 {
            last.store(phase, Ordering::Relaxed);
        }
    }

    fn load(
        &self,
        load: impl FnOnce() -> io::Result<Option<String>>,
        validate: fn(&str) -> bool,
    ) -> io::Result<(Option<String>, TabSession)> {
        self.mark(Self::READING);
        let initial = load().and_then(|raw| {
            let snapshot = match &raw {
                None => TabSession::default(),
                Some(text) => {
                    self.mark(Self::DECODING);
                    codec::decode(text, validate).ok_or(ErrorKind::InvalidData)?
                }
            };
            Ok((raw, snapshot))
        });
        self.mark(Self::SENDING);
        initial
    }

    fn timeout(&self) -> io::Error {
        let Some(last) = &self.0 else {
            return ErrorKind::TimedOut.into();
        };
        let phase = match last.load(Ordering::Relaxed) {
            Self::READING => "reading",
            Self::DECODING => "decoding",
            Self::SENDING => "sending",
            _ => "not started",
        };
        io::Error::new(
            ErrorKind::TimedOut,
            format!("timed out; last observed phase: {phase}"),
        )
    }
}

fn wait<T>(rx: &Receiver<io::Result<T>>, budget: Duration, trace: &OpenTrace) -> io::Result<T> {
    rx.recv_timeout(budget).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => trace.timeout(),
        mpsc::RecvTimeoutError::Disconnected => ErrorKind::BrokenPipe.into(),
    })?
}

/// One process-owned writer for the window. The worker holds the
/// mailbox lock only to take a snapshot, never during file operations.
pub struct Store {
    current: TabSession,
    validate: fn(&str) -> bool,
    pending: Arc<Mutex<Option<TabSession>>>,
    wake: SyncSender<()>,
    done: Receiver<io::Result<()>>,
}

impl Store {
    /// Inject an absolute settings path and a pure toolkit placement parser.
    /// On any error use ephemeral defaults; no writer is returned.
    pub fn open(path: PathBuf, validate: fn(&str) -> bool, budget: Duration) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(ErrorKind::InvalidInput.into());
        }
        Self::spawn(path, validate, budget, read, settings::write_atomic)
    }

    pub(super) fn spawn(
        path: PathBuf,
        validate: fn(&str) -> bool,
        budget: Duration,
        load: impl Fn(&Path) -> io::Result<Option<String>> + Send + 'static,
        save: impl Fn(&Path, &str) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let trace = OpenTrace::new(
            std::env::var_os("MDFILE_SESSION_TRACE").as_deref() == Some("1".as_ref()),
        );
        let worker = trace.clone();
        let (loaded, start) = mpsc::channel();
        let (wake, work) = mpsc::sync_channel(1);
        let (finish, done) = mpsc::channel();
        let pending = Arc::new(Mutex::new(None));
        let inbox = Arc::clone(&pending);
        thread::Builder::new()
            .name("mdfile-settings".into())
            .spawn(move || {
                let initial = worker.load(|| load(&path), validate);
                let mut previous = match initial {
                    Ok((raw, snapshot)) => {
                        if loaded.send(Ok(snapshot)).is_err() {
                            return;
                        }
                        raw
                    }
                    Err(error) => {
                        let _ = loaded.send(Err(error));
                        return;
                    }
                };
                let result = (|| {
                    while work.recv().is_ok() {
                        let next = inbox.lock().unwrap().take();
                        let Some(snapshot) = next else { continue };
                        let text = codec::encode(&snapshot);
                        if previous.as_ref() == Some(&text) {
                            continue;
                        }
                        // One nonblocking attempt. Serialize the comparison
                        // and replacement, including across mdfile processes.
                        let _lock = lock_writer(&path)?;
                        if load(&path)? != previous {
                            return Err(io::Error::other("settings changed on disk"));
                        }
                        save(&path, &text)?;
                        previous = Some(text);
                    }
                    Ok(())
                })();
                let _ = finish.send(result);
            })?;
        Ok(Self {
            current: wait(&start, budget, &trace)?,
            validate,
            pending,
            wake,
            done,
        })
    }

    pub fn snapshot(&self) -> &Snapshot {
        self.current.snapshot()
    }

    pub fn session(&self) -> &TabSession {
        &self.current
    }

    pub fn set_tabs(&mut self, tabs: &[TabDescriptor], active_index: usize) -> io::Result<()> {
        self.set_split_tabs(tabs, BTreeMap::new(), active_index)
    }

    pub fn set_split_tabs(
        &mut self,
        tabs: &[TabDescriptor],
        splits: BTreeMap<usize, SavedSplit>,
        active_index: usize,
    ) -> io::Result<()> {
        if !tabs.is_empty()
            && active_index == self.current.active_index
            && tabs == self.current.tabs
            && splits == self.current.splits
        {
            return Ok(());
        }
        let mut candidate = self.current.clone();
        candidate.set_split_tabs(tabs, splits, active_index)?;
        self.queue(candidate)
    }

    pub fn set_preferences(&mut self, preferences: Preferences) -> io::Result<()> {
        if self.snapshot().preferences == preferences {
            return Ok(());
        }
        let mut candidate = self.current.clone();
        candidate.snapshot.preferences = preferences;
        self.queue(candidate)
    }

    pub fn set_placement(&mut self, placement: String) -> io::Result<()> {
        if !codec::valid_placement(&placement, self.validate) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.snapshot().window.placement.as_ref() == Some(&placement) {
            return Ok(());
        }
        let mut candidate = self.current.clone();
        candidate.snapshot.window.placement = Some(placement);
        self.queue(candidate)
    }

    /// `None` (no Ready listing) preserves the last good strip. A legacy
    /// commit replaces the full strip even if the active folder is equal.
    pub fn set_committed(&mut self, tab: Option<Tab>) -> io::Result<()> {
        let Some(tab) = tab else { return Ok(()) };
        self.set_tabs(&[TabDescriptor::Folder(tab)], 0)
    }

    fn queue(&mut self, candidate: TabSession) -> io::Result<()> {
        let snapshot = candidate.clone();
        // Wake under the mailbox lock: the worker can't take the snapshot
        // before installation, and a disconnect leaves both values intact.
        let mut pending = self.pending.lock().unwrap();
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => {
                *pending = Some(snapshot);
                self.current = candidate;
                Ok(())
            }
            Err(TrySendError::Disconnected(())) => Err(ErrorKind::BrokenPipe.into()),
        }
    }

    /// Drain the latest snapshot. Timeout detaches; an OS write may still finish.
    pub fn shutdown(self, budget: Duration) -> io::Result<()> {
        drop(self.wake);
        wait(&self.done, budget, &OpenTrace::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        location::{FolderPath, PathRoot},
        session::OpenIn,
    };

    #[test]
    fn blocked_loader_reports_only_the_observed_phase_when_enabled() {
        let guard = Duration::from_secs(5);
        for enabled in [false, true] {
            let trace = OpenTrace::new(enabled);
            let worker = trace.clone();
            let (entered, ready) = mpsc::channel();
            let (release, gate) = mpsc::channel();
            let (loaded, start) = mpsc::channel();
            thread::spawn(move || {
                let result = worker.load(
                    || {
                        entered.send(()).unwrap();
                        gate.recv_timeout(guard).unwrap();
                        Ok(None)
                    },
                    |_| true,
                );
                loaded.send(result).unwrap();
            });
            ready.recv_timeout(guard).unwrap();
            let error = wait(&start, Duration::ZERO, &trace).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::TimedOut);
            let message = if enabled {
                "timed out; last observed phase: reading"
            } else {
                "timed out"
            };
            assert_eq!(error.to_string(), message);
            release.send(()).unwrap();
            start.recv_timeout(guard).unwrap().unwrap();
            if enabled {
                assert_eq!(
                    trace.timeout().to_string(),
                    "timed out; last observed phase: sending"
                );
            }
        }
    }

    #[test]
    fn trace_distinguishes_unscheduled_worker_from_loader_timeout() {
        let trace = OpenTrace::new(true);
        let (tx, rx) = mpsc::channel::<io::Result<()>>();
        let error = wait(&rx, Duration::ZERO, &trace).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert_eq!(
            error.to_string(),
            "timed out; last observed phase: not started"
        );
        tx.send(Err(io::Error::new(ErrorKind::TimedOut, "loader timeout")))
            .unwrap();
        let error = wait(&rx, Duration::ZERO, &trace).unwrap_err();
        assert_eq!(error.to_string(), "loader timeout");
    }

    #[test]
    fn disconnected_writer_rejects_retries_without_replacing_the_mailbox() {
        let (wake, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        let mut original = TabSession::default();
        original.set_tabs(&[TabDescriptor::Home], 0).unwrap();
        let mut store = Store {
            current: original.clone(),
            validate: |_| true,
            pending: Arc::new(Mutex::new(Some(original.clone()))),
            wake,
            done: mpsc::channel().1,
        };
        let folder = TabDescriptor::folder(FolderPath::new(PathRoot::Drive('C'), vec![]));
        let TabDescriptor::Folder(tab) = &folder else {
            unreachable!()
        };
        let mut check = |set: &dyn Fn(&mut Store) -> io::Result<()>| {
            for _ in 0..2 {
                assert_eq!(set(&mut store).unwrap_err().kind(), ErrorKind::BrokenPipe);
            }
            assert_eq!(store.session(), &original);
            assert_eq!(store.pending.lock().unwrap().as_ref(), Some(&original));
        };
        check(&|s| s.set_tabs(&[TabDescriptor::Home, folder.clone()], 1));
        check(&|s| {
            s.set_preferences(Preferences {
                open_in: OpenIn::NewWindow,
            })
        });
        check(&|s| s.set_placement("normal".into()));
        check(&|s| s.set_committed(Some(tab.clone())));
    }
}
