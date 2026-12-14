//! Thin real adapters over `mdshared_app::dirlist::FolderRead` and
//! `mdshared_app::dirwatch::DirWatcher`.
//!
//! Watcher registration runs on a short-lived worker thread so `DirWatcher::builder::start`
//! (which blocks waiting for native watch registration) can never freeze the UI thread.
//! Outstanding registrations for a remote server key (including abandoned attempts whose
//! thread has not yet returned) are capped at [`MAX_PENDING_WATCHES_PER_SERVER`] so a hung
//! share cannot exhaust worker threads or the toolkit's 64-watcher limit.

use super::{
    FolderReader, FolderWatcher, MAX_PENDING_WATCHES_PER_SERVER, PendingWatch, ReadHandle,
    ReaderEvent, ReaderId, WatchHandle, WatchInit, WatchOptions, WatchStart,
};
use crate::location::FolderPath;
use mdshared_app::dirlist::{BatchOptions, Entry, FolderRead, ReadEvent};
use mdshared_app::dirwatch::{DirWatcher, Signal};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::thread;

type WakeFn = Arc<dyn Fn() + Send + Sync>;
type ServerFlightMap = Arc<Mutex<HashMap<String, usize>>>;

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

/// Production [`FolderWatcher`] backed by [`DirWatcher::builder`], registering off the UI thread
/// with a per-server in-flight cap shared across clones.
///
/// Panes and tabs in the same process must share clones of one [`RealFolderWatcher`]
/// instance so the per-server registration cap (`MAX_PENDING_WATCHES_PER_SERVER`) applies
/// across panes and waking on slot release lets deferred panes proceed.
#[derive(Clone)]
pub struct RealFolderWatcher {
    wake: WakeFn,
    inflight_by_server: ServerFlightMap,
}

impl RealFolderWatcher {
    /// Creates a watcher factory that invokes `wake` when registration completes or settled changes arrive.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            wake: Arc::new(wake),
            inflight_by_server: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

struct PendingState {
    in_flight: bool,
    cancelled: bool,
    result: Option<io::Result<DirWatcher>>,
}

impl PendingState {
    fn new() -> Self {
        Self {
            in_flight: true,
            cancelled: false,
            result: None,
        }
    }
}

/// RAII guard releasing the in-flight flag and per-server counter when the registration
/// worker actually returns (even if cancelled or panicked).
struct WorkerFlightGuard {
    state: Arc<Mutex<PendingState>>,
    server_slot: Option<(ServerFlightMap, String)>,
}

impl Drop for WorkerFlightGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = false;
        }
        if let Some((map, key)) = self.server_slot.take() {
            let mut counts = map.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(count) = counts.get_mut(&key) {
                if *count <= 1 {
                    counts.remove(&key);
                } else {
                    *count -= 1;
                }
            }
        }
    }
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

    fn is_in_flight(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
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
    ) -> io::Result<WatchInit<Self::Pending>> {
        let server_slot = if let Some(key) = options.remote_key {
            let mut counts = self
                .inflight_by_server
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = counts.entry(key.clone()).or_insert(0);
            if *entry >= MAX_PENDING_WATCHES_PER_SERVER {
                return Ok(WatchInit::ServerBusy);
            }
            *entry += 1;
            Some((Arc::clone(&self.inflight_by_server), key))
        } else {
            None
        };

        let folder = path.to_path_buf();
        let state = Arc::new(Mutex::new(PendingState::new()));
        let worker_state = Arc::clone(&state);
        let ready_wake = Arc::clone(&self.wake);
        let event_wake = Arc::clone(&self.wake);

        let had_remote_slot = server_slot.is_some();
        let guard = WorkerFlightGuard {
            state: Arc::clone(&state),
            server_slot,
        };

        let spawn_result = thread::Builder::new()
            .name("mdfile-watch-init".into())
            .spawn(move || {
                let flight = guard;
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
                    let mut st = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.cancelled {
                        drop(st);
                        // Drop the stale watcher on the worker thread instead of publishing it.
                        drop(result);
                        false
                    } else {
                        st.result = Some(result);
                        true
                    }
                };
                // Release in-flight state and per-server slot before waking the caller.
                drop(flight);
                if should_wake || had_remote_slot {
                    ready_wake();
                }
            });

        // If spawning failed, `guard` was moved into the closure and dropped inside `spawn`,
        // automatically releasing `in_flight` and the per-server slot.
        spawn_result?;

        Ok(WatchInit::Started(RealPendingWatch { state }))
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
