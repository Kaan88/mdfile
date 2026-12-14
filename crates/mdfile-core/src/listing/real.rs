//! Thin real adapters over `mdshared_app::dirlist::FolderRead` and
//! `mdshared_app::dirwatch::DirWatcher`.
//!
//! Watcher registration runs on a short-lived worker thread so `DirWatcher::builder::start`
//! (which blocks waiting for native watch registration) can never freeze the UI thread.

use super::{
    FolderReader, FolderWatcher, PendingWatch, ReadHandle, ReaderEvent, ReaderId, WatchHandle,
    WatchOptions, WatchStart,
};
use crate::location::FolderPath;
use mdshared_app::dirlist::{BatchOptions, Entry, FolderRead, ReadEvent};
use mdshared_app::dirwatch::{DirWatcher, Signal};
use std::io;
use std::sync::{Arc, Mutex};
use std::thread;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// Production [`FolderReader`] backed by [`FolderRead::start_streaming`].
#[derive(Clone)]
pub struct RealFolderReader {
    wake: WakeFn,
}

impl RealFolderReader {
    /// Creates a reader that invokes `wake` whenever new stream events or completion arrive.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            wake: Arc::new(wake),
        }
    }
}

impl FolderReader for RealFolderReader {
    type Read = RealReadHandle;

    fn start_read(&mut self, path: &FolderPath, options: BatchOptions) -> io::Result<Self::Read> {
        let wake = Arc::clone(&self.wake);
        let read = FolderRead::start_streaming(path.to_path_buf(), options, move || wake())?;
        Ok(RealReadHandle { read })
    }
}

/// Active streaming [`FolderRead`] handle.
pub struct RealReadHandle {
    read: FolderRead,
}

impl ReadHandle for RealReadHandle {
    fn id(&self) -> ReaderId {
        self.read.id().into()
    }

    fn take_events(&mut self) -> Vec<ReaderEvent> {
        self.read
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                ReadEvent::Batch { id, entries } => Some(ReaderEvent::Batch {
                    id: id.into(),
                    entries,
                }),
                ReadEvent::Error { id, error } => Some(ReaderEvent::Error {
                    id: id.into(),
                    error,
                }),
                ReadEvent::Complete { id, total } => Some(ReaderEvent::Complete {
                    id: id.into(),
                    total,
                }),
                _ => None,
            })
            .collect()
    }

    fn take_checked(&mut self) -> Option<io::Result<Vec<Entry>>> {
        self.read.take_checked().map(|(_, result)| result)
    }

    fn cancel(&mut self) {
        self.read.cancel();
    }
}

/// Production [`FolderWatcher`] backed by [`DirWatcher::builder`], registering off the UI thread.
#[derive(Clone)]
pub struct RealFolderWatcher {
    wake: WakeFn,
}

impl RealFolderWatcher {
    /// Creates a watcher factory that invokes `wake` when registration completes or settled changes arrive.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            wake: Arc::new(wake),
        }
    }
}

#[derive(Default)]
struct PendingState {
    cancelled: bool,
    result: Option<io::Result<DirWatcher>>,
}

/// Handle to a background [`DirWatcher`] registration in flight.
pub struct RealPendingWatch {
    state: Arc<Mutex<PendingState>>,
}

impl PendingWatch for RealPendingWatch {
    type Watch = RealWatchHandle;

    fn poll_ready(&mut self) -> WatchStart<Self::Watch> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.cancelled {
            state.result = None;
            return WatchStart::Pending;
        }
        match state.result.take() {
            None => WatchStart::Pending,
            Some(Ok(watcher)) => WatchStart::Ready(RealWatchHandle { watcher }),
            Some(Err(err)) => WatchStart::Failed(err),
        }
    }

    fn cancel(&mut self) {
        let dropped = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.cancelled = true;
            state.result.take()
        };
        drop(dropped);
    }
}

impl Drop for RealPendingWatch {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl FolderWatcher for RealFolderWatcher {
    type Watch = RealWatchHandle;
    type Pending = RealPendingWatch;

    fn start_watch(
        &mut self,
        path: &FolderPath,
        options: WatchOptions,
    ) -> io::Result<Self::Pending> {
        let folder = path.to_path_buf();
        let state = Arc::new(Mutex::new(PendingState::default()));
        let worker_state = Arc::clone(&state);
        let ready_wake = Arc::clone(&self.wake);
        let event_wake = Arc::clone(&self.wake);

        thread::Builder::new()
            .name("mdfile-watch-init".into())
            .spawn(move || {
                let mut builder = DirWatcher::builder(folder);
                if options.periodic_reconcile {
                    if let Some(entries) = options.initial_entries {
                        builder = builder.initial_entries(entries);
                    }
                } else {
                    builder = builder.reconcile_interval(None);
                }

                let result = builder.start(move || event_wake());
                let should_wake = {
                    let mut guard = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.cancelled {
                        drop(guard);
                        // Drop the stale watcher on the worker thread instead of publishing it.
                        drop(result);
                        false
                    } else {
                        guard.result = Some(result);
                        true
                    }
                };
                if should_wake {
                    ready_wake();
                }
            })?;

        Ok(RealPendingWatch { state })
    }
}

/// Active [`DirWatcher`] handle.
pub struct RealWatchHandle {
    watcher: DirWatcher,
}

impl WatchHandle for RealWatchHandle {
    fn take_with_snapshot(&mut self) -> (Vec<Signal>, Option<Vec<Entry>>) {
        // Acknowledge before taking per DirWatcher's wake contract.
        self.watcher.woken();
        self.watcher.take_with_snapshot()
    }
}
