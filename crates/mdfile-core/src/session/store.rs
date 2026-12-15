use super::{Preferences, Snapshot, Tab, codec};
use mdshared_app::settings;
use std::{
    fs::File,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::Duration,
};

fn read(path: &Path) -> io::Result<Option<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut text = String::new();
    file.take(codec::MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > codec::MAX_BYTES {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Some(text))
}

fn wait<T>(rx: &Receiver<io::Result<T>>, budget: Duration) -> io::Result<T> {
    rx.recv_timeout(budget).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => ErrorKind::TimedOut,
        mpsc::RecvTimeoutError::Disconnected => ErrorKind::BrokenPipe,
    })?
}

/// One process-owned writer for the M1 window. The worker holds the
/// mailbox lock only to take a snapshot, never during file operations.
pub struct Store {
    current: Snapshot,
    validate: fn(&str) -> bool,
    pending: Arc<Mutex<Option<Snapshot>>>,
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
        let (loaded, start) = mpsc::channel();
        let (wake, work) = mpsc::sync_channel(1);
        let (finish, done) = mpsc::channel();
        let pending = Arc::new(Mutex::new(None));
        let inbox = Arc::clone(&pending);
        thread::Builder::new()
            .name("mdfile-settings".into())
            .spawn(move || {
                let initial = load(&path).and_then(|raw| {
                    let snapshot = match &raw {
                        None => Snapshot::default(),
                        Some(text) => {
                            codec::decode(text, validate).ok_or(ErrorKind::InvalidData)?
                        }
                    };
                    Ok((raw, snapshot))
                });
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
                        // Don't overwrite external changes or a now-unreadable file.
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
            current: wait(&start, budget)?,
            validate,
            pending,
            wake,
            done,
        })
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.current
    }

    pub fn set_preferences(&mut self, preferences: Preferences) -> io::Result<()> {
        if self.current.preferences == preferences {
            return Ok(());
        }
        self.current.preferences = preferences;
        self.queue()
    }

    pub fn set_placement(&mut self, placement: String) -> io::Result<()> {
        if !codec::valid_placement(&placement, self.validate) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.current.window.placement.as_ref() == Some(&placement) {
            return Ok(());
        }
        self.current.window.placement = Some(placement);
        self.queue()
    }

    /// `None` (no Ready listing) preserves the last good visit.
    pub fn set_committed(&mut self, tab: Option<Tab>) -> io::Result<()> {
        let Some(tab) = tab else { return Ok(()) };
        if self.current.window.tab.as_ref() == Some(&tab) {
            return Ok(());
        }
        if !codec::valid_tab(&tab) {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.current.window.tab = Some(tab);
        self.queue()
    }

    fn queue(&self) -> io::Result<()> {
        let snapshot = self.current.clone();
        *self.pending.lock().unwrap() = Some(snapshot);
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
            Err(TrySendError::Disconnected(())) => Err(ErrorKind::BrokenPipe.into()),
        }
    }

    /// Drain the latest snapshot. Timeout detaches; an OS write may still finish.
    pub fn shutdown(self, budget: Duration) -> io::Result<()> {
        drop(self.wake);
        wait(&self.done, budget)
    }
}
