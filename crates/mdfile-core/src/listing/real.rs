//! Production adapters over `mdshared_app::dirlist::FolderRead` and
//! `mdshared_app::dirwatch::DirWatcher`, wired to the process-wide [`NetServices`].
//!
//! - Production panes are constructed with [`real_pane_listing`] (returning [`RealPaneListing`]),
//!   which replaces [`AlwaysReachable`](super::AlwaysReachable) with the process-wide
//!   [`ReachabilityCache`].
//! - Local folder reads delegate directly to [`FolderRead::start_streaming`].
//! - Remote folder reads (UNC shares and mapped network drives classified by [`NetServices`]) run
//!   on per-server-capped workers guarded by [`ServerPermit`](crate::net::ServerPermit) and
//!   [`CancelSignal`] (invoking Win32 `CancelSynchronousIo` via `mdfile-win` when abandoned).
//! - Watcher registrations run on short-lived worker threads governed by the same process-wide
//!   [`ServerLimiter`](crate::net::ServerLimiter) and [`CancelSignal`].

use super::{
    FolderReader, FolderWatcher, PaneListing, PendingWatch, ReadHandle, ReaderEvent, ReaderId,
    WatchHandle, WatchInit, WatchOptions, WatchStart,
};
use crate::location::FolderPath;
use crate::net::{
    CancelSignal, NetServices, OpKind, PermitHandle, ReachabilityCache, ServerKey, ServerPermit,
};
use mdshared_app::dirlist::{BatchOptions, Entry, FolderRead, Kind, ReadEvent};
use mdshared_app::dirwatch::{DirWatcher, Signal};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// High bit separating remote-worker [`ReaderId`]s from [`FolderRead::id`] values.
const REMOTE_READ_ID_BASE: u64 = 1u64 << 63;

/// Streaming flush intervals for remote folder reads (PLAN §5.3).
const REMOTE_FIRST_BATCH_AFTER: Duration = Duration::from_millis(30);
const REMOTE_NEXT_BATCH_AFTER: Duration = Duration::from_millis(100);
const REMOTE_FIRST_BATCH_CAP: usize = 256;
const REMOTE_NEXT_BATCH_CAP: usize = 1_024;

/// Production [`PaneListing`] wired to [`RealFolderReader`], [`RealFolderWatcher`], and the
/// process-wide [`ReachabilityCache`].
pub type RealPaneListing = PaneListing<RealFolderReader, RealFolderWatcher, ReachabilityCache>;

/// Constructs a production [`RealPaneListing`] backed by the shared process-wide [`NetServices`].
///
/// Every pane across tabs and windows in a process should be constructed from the same
/// [`NetServices`] (owned by [`crate::state::SharedCaches::net`]) so the 30 s host reachability
/// cache and per-server concurrency caps are shared process-wide.
pub fn real_pane_listing(
    net: &NetServices,
    wake: impl Fn() + Send + Sync + 'static,
) -> RealPaneListing {
    let wake: WakeFn = Arc::new(wake);
    let reader_wake = Arc::clone(&wake);
    let watcher_wake = wake;
    let reader = RealFolderReader::with_net(net.clone(), move || reader_wake());
    let watcher = RealFolderWatcher::with_net(net.clone(), move || watcher_wake());
    PaneListing::with_reachability(reader, watcher, net.reachability().clone())
}

/// Production [`FolderReader`] backed by [`FolderRead::start_streaming`] for local folders and
/// per-server-capped, cancellable streaming workers for remote shares.
#[derive(Clone)]
pub struct RealFolderReader {
    net: NetServices,
    wake: WakeFn,
    next_remote_id: Arc<AtomicU64>,
}

impl RealFolderReader {
    /// Creates a reader with a standalone default [`NetServices`].
    ///
    /// Prefer [`Self::with_net`] or [`real_pane_listing`] in production so panes share one
    /// process-wide reachability cache, concurrency limiter, and platform I/O canceller.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_net(NetServices::default(), wake)
    }

    /// Creates a reader wired to the shared process-wide [`NetServices`].
    pub fn with_net(net: NetServices, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            net,
            wake: Arc::new(wake),
            next_remote_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Returns the shared [`NetServices`] used by this reader.
    pub fn net(&self) -> &NetServices {
        &self.net
    }

    fn start_remote_read(
        &self,
        path: &FolderPath,
        server_key: ServerKey,
    ) -> io::Result<RealReadHandle> {
        let (permit, permit_handle) = self
            .net
            .limiter()
            .try_acquire(Some(server_key), OpKind::FolderRead)
            .map_err(|busy| io::Error::new(io::ErrorKind::WouldBlock, busy))?;

        let seq = self.next_remote_id.fetch_add(1, Ordering::Relaxed);
        let id = ReaderId::new(REMOTE_READ_ID_BASE | seq);
        let cancel = CancelSignal::new();
        let shared = Arc::new(Mutex::new(RemoteReadShared::new()));

        let worker_shared = Arc::clone(&shared);
        let worker_cancel = cancel.clone();
        let canceller = Arc::clone(self.net.canceller());
        let wake = Arc::clone(&self.wake);
        let folder = path.to_path_buf();

        let guard = RemoteReadWorkerGuard {
            permit: Some(permit),
            wake: Some(Arc::clone(&self.wake)),
        };

        thread::Builder::new()
            .name("mdfile-remote-read".into())
            .spawn(move || {
                let _guard = guard;
                let Some(scope) = worker_cancel.enter_scope(&*canceller) else {
                    return;
                };
                run_remote_folder_read(id, folder, &worker_cancel, &worker_shared, &wake);
                drop(scope);
            })?;

        Ok(RealReadHandle {
            inner: RealReadInner::Remote(RemoteReadHandle {
                id,
                cancel,
                permit_handle,
                shared,
                cancelled_or_done: false,
            }),
        })
    }
}

impl FolderReader for RealFolderReader {
    type Read = RealReadHandle;

    fn start_read(&mut self, path: &FolderPath, options: BatchOptions) -> io::Result<Self::Read> {
        if let Some(server_key) = self.net.reachability().server_key_for_folder(path) {
            return self.start_remote_read(path, server_key);
        }
        let wake = Arc::clone(&self.wake);
        let read = FolderRead::start_streaming(path.to_path_buf(), options, move || wake())?;
        Ok(RealReadHandle {
            inner: RealReadInner::Local(read),
        })
    }
}

struct RemoteReadShared {
    events: Vec<ReaderEvent>,
    final_result: Option<io::Result<Vec<Entry>>>,
    cancelled: bool,
}

impl RemoteReadShared {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            final_result: None,
            cancelled: false,
        }
    }
}

/// RAII guard releasing the remote read [`ServerPermit`] and waking deferred callers when
/// the worker thread actually exits (including on cancellation or panic unwind).
struct RemoteReadWorkerGuard {
    permit: Option<ServerPermit>,
    wake: Option<WakeFn>,
}

impl Drop for RemoteReadWorkerGuard {
    fn drop(&mut self) {
        drop(self.permit.take());
        if let Some(wake) = self.wake.take() {
            wake();
        }
    }
}

struct RemoteReadHandle {
    id: ReaderId,
    cancel: CancelSignal,
    permit_handle: PermitHandle,
    shared: Arc<Mutex<RemoteReadShared>>,
    cancelled_or_done: bool,
}

impl RemoteReadHandle {
    fn cancel_inner(&mut self) {
        if self.cancelled_or_done {
            return;
        }
        self.cancelled_or_done = true;
        // Move permit from active -> abandoned while keeping the slot counted until worker exit.
        self.permit_handle.mark_abandoned();
        // Trigger non-blocking CancelSynchronousIo on Windows where supported.
        let _ = self.cancel.cancel();
        let dropped = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.cancelled = true;
            st.events.clear();
            st.final_result.take()
        };
        drop(dropped);
    }
}

impl Drop for RemoteReadHandle {
    fn drop(&mut self) {
        self.cancel_inner();
    }
}

enum RealReadInner {
    Local(FolderRead),
    Remote(RemoteReadHandle),
}

/// Active streaming folder read handle (local `FolderRead` or remote net-guarded worker).
pub struct RealReadHandle {
    inner: RealReadInner,
}

impl ReadHandle for RealReadHandle {
    fn id(&self) -> ReaderId {
        match &self.inner {
            RealReadInner::Local(read) => read.id().into(),
            RealReadInner::Remote(remote) => remote.id,
        }
    }

    fn take_events(&mut self) -> Vec<ReaderEvent> {
        match &mut self.inner {
            RealReadInner::Local(read) => read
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
                .collect(),
            RealReadInner::Remote(remote) => {
                let mut st = remote.shared.lock().unwrap_or_else(|e| e.into_inner());
                if st.cancelled {
                    st.events.clear();
                    return Vec::new();
                }
                std::mem::take(&mut st.events)
            }
        }
    }

    fn take_checked(&mut self) -> Option<io::Result<Vec<Entry>>> {
        match &mut self.inner {
            RealReadInner::Local(read) => read.take_checked().map(|(_, result)| result),
            RealReadInner::Remote(remote) => {
                let mut st = remote.shared.lock().unwrap_or_else(|e| e.into_inner());
                if st.cancelled {
                    st.final_result = None;
                    return None;
                }
                let result = st.final_result.take();
                if result.is_some() {
                    remote.cancelled_or_done = true;
                }
                result
            }
        }
    }

    fn cancel(&mut self) {
        match &mut self.inner {
            RealReadInner::Local(read) => read.cancel(),
            RealReadInner::Remote(remote) => remote.cancel_inner(),
        }
    }
}

fn run_remote_folder_read(
    id: ReaderId,
    folder: PathBuf,
    cancel: &CancelSignal,
    shared: &Arc<Mutex<RemoteReadShared>>,
    wake: &WakeFn,
) {
    stream_remote_entries(
        id,
        || {
            let iter = std::fs::read_dir(&folder)?;
            Ok(iter.map(|item| item.map(|dir_entry| dir_entry_to_listing_entry(&dir_entry))))
        },
        REMOTE_FIRST_BATCH_CAP,
        REMOTE_NEXT_BATCH_CAP,
        cancel,
        shared,
        wake,
    );
}

fn stream_remote_entries<I>(
    id: ReaderId,
    open_dir: impl FnOnce() -> io::Result<I>,
    first_batch_cap: usize,
    next_batch_cap: usize,
    cancel: &CancelSignal,
    shared: &Arc<Mutex<RemoteReadShared>>,
    wake: &WakeFn,
) where
    I: Iterator<Item = io::Result<Entry>>,
{
    if cancel.is_cancelled() {
        return;
    }

    let mut dir_iter = match open_dir() {
        Ok(iter) => iter,
        Err(err) => {
            if cancel.is_cancelled() {
                return;
            }
            let summary_err = io::Error::new(err.kind(), err.to_string());
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            if !st.cancelled {
                st.events.push(ReaderEvent::Error {
                    id,
                    error: summary_err,
                });
                st.final_result = Some(Err(err));
                st.events.push(ReaderEvent::Complete { id, total: 0 });
                drop(st);
                wake();
            }
            return;
        }
    };

    let mut all_entries = Vec::new();
    let mut pending_batch = Vec::new();
    let mut sent_first_batch = false;
    let mut last_flush = Instant::now();

    loop {
        if cancel.is_cancelled() {
            return;
        }
        let Some(item) = dir_iter.next() else {
            break;
        };
        if cancel.is_cancelled() {
            return;
        }
        match item {
            Ok(entry) => {
                all_entries.push(entry.clone());
                pending_batch.push(entry);

                let (batch_interval, batch_cap) = if sent_first_batch {
                    (REMOTE_NEXT_BATCH_AFTER, next_batch_cap)
                } else {
                    (REMOTE_FIRST_BATCH_AFTER, first_batch_cap)
                };
                if pending_batch.len() >= batch_cap || last_flush.elapsed() >= batch_interval {
                    let batch = std::mem::take(&mut pending_batch);
                    if !push_remote_event(shared, ReaderEvent::Batch { id, entries: batch }) {
                        return;
                    }
                    sent_first_batch = true;
                    last_flush = Instant::now();
                    wake();
                }
            }
            Err(error) => {
                if cancel.is_cancelled() {
                    return;
                }
                if !push_remote_event(shared, ReaderEvent::Error { id, error }) {
                    return;
                }
                wake();
            }
        }
    }

    if cancel.is_cancelled() {
        return;
    }

    let total = all_entries.len();
    let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
    if st.cancelled {
        return;
    }
    if !pending_batch.is_empty() {
        st.events.push(ReaderEvent::Batch {
            id,
            entries: pending_batch,
        });
    }
    st.final_result = Some(Ok(all_entries));
    st.events.push(ReaderEvent::Complete { id, total });
    drop(st);
    wake();
}

fn push_remote_event(shared: &Arc<Mutex<RemoteReadShared>>, event: ReaderEvent) -> bool {
    let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
    if st.cancelled {
        return false;
    }
    st.events.push(event);
    true
}

fn dir_entry_to_listing_entry(dir_entry: &std::fs::DirEntry) -> Entry {
    let path = dir_entry.path();
    let name = dir_entry.file_name().to_string_lossy().into_owned();
    // DirEntry::file_type and DirEntry::metadata do not follow symlinks (and reuse cached
    // WIN32_FIND_DATAW on Windows without extra network round-trips).
    let kind = match dir_entry.file_type() {
        Ok(ft) if ft.is_dir() => Kind::Folder,
        Ok(ft) if ft.is_file() => Kind::File,
        _ => Kind::Other,
    };
    let meta = dir_entry.metadata().ok();
    let size = if kind == Kind::File {
        meta.as_ref().map_or(0, std::fs::Metadata::len)
    } else {
        0
    };
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    let created = meta.as_ref().and_then(|m| m.created().ok());
    let hidden = is_entry_hidden(&name, meta.as_ref());

    Entry {
        path,
        name,
        kind,
        size,
        modified,
        created,
        hidden,
    }
}

#[cfg(windows)]
fn is_entry_hidden(_name: &str, meta: Option<&std::fs::Metadata>) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.is_some_and(|m| (m.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0)
}

#[cfg(not(windows))]
fn is_entry_hidden(name: &str, _meta: Option<&std::fs::Metadata>) -> bool {
    name.starts_with('.')
}

/// Production [`FolderWatcher`] backed by [`DirWatcher::builder`], registering off the UI thread
/// with the process-wide per-server cap and [`CancelSignal`] from [`NetServices`].
///
/// Panes and tabs in the same process should share one [`NetServices`] (via [`real_pane_listing`]
/// or [`Self::with_net`]) so the per-server watch cap applies across every pane and window.
#[derive(Clone)]
pub struct RealFolderWatcher {
    net: NetServices,
    wake: WakeFn,
}

impl RealFolderWatcher {
    /// Creates a watcher factory with a standalone default [`NetServices`].
    ///
    /// Prefer [`Self::with_net`] or [`real_pane_listing`] in production.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_net(NetServices::default(), wake)
    }

    /// Creates a watcher factory wired to the shared process-wide [`NetServices`].
    pub fn with_net(net: NetServices, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            net,
            wake: Arc::new(wake),
        }
    }

    /// Returns the shared [`NetServices`] used by this watcher factory.
    pub fn net(&self) -> &NetServices {
        &self.net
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

/// RAII guard releasing the in-flight flag and per-server [`ServerPermit`] when the registration
/// worker actually returns (even if cancelled or panicked).
struct WorkerFlightGuard {
    state: Arc<Mutex<PendingState>>,
    permit: Option<ServerPermit>,
}

impl Drop for WorkerFlightGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = false;
        }
        drop(self.permit.take());
    }
}

/// Handle to a background [`DirWatcher`] registration in flight.
pub struct RealPendingWatch {
    state: Arc<Mutex<PendingState>>,
    cancel: CancelSignal,
    permit_handle: PermitHandle,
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
        self.permit_handle.mark_abandoned();
        let _ = self.cancel.cancel();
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
        let server_key = options
            .remote_key
            .as_deref()
            .map(ServerKey::from_raw)
            .or_else(|| self.net.reachability().server_key_for_folder(path));
        let had_remote_slot = server_key.is_some();

        let (permit, permit_handle) = match self
            .net
            .limiter()
            .try_acquire(server_key, OpKind::WatchRegister)
        {
            Ok(pair) => pair,
            Err(_) => return Ok(WatchInit::ServerBusy),
        };

        let folder = path.to_path_buf();
        let state = Arc::new(Mutex::new(PendingState::new()));
        let cancel = CancelSignal::new();

        let worker_state = Arc::clone(&state);
        let worker_cancel = cancel.clone();
        let canceller = Arc::clone(self.net.canceller());
        let ready_wake = Arc::clone(&self.wake);
        let event_wake = Arc::clone(&self.wake);

        let guard = WorkerFlightGuard {
            state: Arc::clone(&state),
            permit: Some(permit),
        };

        let spawn_result = thread::Builder::new()
            .name("mdfile-watch-init".into())
            .spawn(move || {
                let flight = guard;
                let Some(scope) = worker_cancel.enter_scope(&*canceller) else {
                    drop(flight);
                    if had_remote_slot {
                        ready_wake();
                    }
                    return;
                };

                let mut builder = DirWatcher::builder(folder);
                if options.periodic_reconcile {
                    if let Some(entries) = options.initial_entries {
                        builder = builder.initial_entries(entries);
                    }
                } else {
                    builder = builder.reconcile_interval(None);
                }

                let result = builder.start(move || event_wake());
                drop(scope);

                let should_wake = {
                    let mut st = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.cancelled || worker_cancel.is_cancelled() {
                        drop(st);
                        // Drop the stale watcher on the worker thread instead of publishing it.
                        drop(result);
                        false
                    } else {
                        st.result = Some(result);
                        true
                    }
                };
                // Release in-flight state and per-server permit before waking the caller.
                drop(flight);
                if should_wake || had_remote_slot {
                    ready_wake();
                }
            });

        // If spawning failed, `guard` was moved into the closure and dropped inside `spawn`,
        // automatically releasing `in_flight` and the per-server permit.
        spawn_result?;

        Ok(WatchInit::Started(RealPendingWatch {
            state,
            cancel,
            permit_handle,
        }))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn sample_entry(name: &str) -> Entry {
        Entry {
            path: PathBuf::from(format!(r"\\nas\share\{name}")),
            name: name.to_owned(),
            kind: Kind::File,
            size: 16,
            modified: None,
            created: None,
            hidden: false,
        }
    }

    struct CountingIter {
        items: std::vec::IntoIter<io::Result<Entry>>,
        next_calls: Arc<AtomicUsize>,
    }

    impl Iterator for CountingIter {
        type Item = io::Result<Entry>;

        fn next(&mut self) -> Option<Self::Item> {
            self.next_calls.fetch_add(1, Ordering::SeqCst);
            self.items.next()
        }
    }

    #[test]
    fn remote_stream_skips_open_when_cancelled_before_start() {
        let cancel = CancelSignal::new();
        let _ = cancel.cancel();
        let shared = Arc::new(Mutex::new(RemoteReadShared::new()));
        let open_calls = Arc::new(AtomicUsize::new(0));
        let open_calls_inner = Arc::clone(&open_calls);
        let wake: WakeFn = Arc::new(|| {});

        stream_remote_entries(
            ReaderId::new(1),
            move || {
                open_calls_inner.fetch_add(1, Ordering::SeqCst);
                Ok(std::iter::empty::<io::Result<Entry>>())
            },
            1,
            1,
            &cancel,
            &shared,
            &wake,
        );

        assert_eq!(open_calls.load(Ordering::SeqCst), 0);
        let st = shared.lock().unwrap_or_else(|e| e.into_inner());
        assert!(st.events.is_empty());
        assert!(st.final_result.is_none());
    }

    #[test]
    fn remote_stream_checks_cancellation_before_each_next_after_batch_wake() {
        let cancel = CancelSignal::new();
        let shared = Arc::new(Mutex::new(RemoteReadShared::new()));
        let next_calls = Arc::new(AtomicUsize::new(0));

        // Cancel immediately when the first batch wake fires (before the loop can call next() again).
        let wake_cancel = cancel.clone();
        let wake: WakeFn = Arc::new(move || {
            let _ = wake_cancel.cancel();
        });

        let iter = CountingIter {
            items: vec![
                Ok(sample_entry("first.txt")),
                Ok(sample_entry("second.txt")),
                Ok(sample_entry("third.txt")),
            ]
            .into_iter(),
            next_calls: Arc::clone(&next_calls),
        };

        stream_remote_entries(
            ReaderId::new(2),
            move || Ok(iter),
            1, // flush first batch after 1 entry
            1,
            &cancel,
            &shared,
            &wake,
        );

        // Must have advanced exactly once (for "first.txt") and stopped BEFORE calling next() for "second.txt".
        assert_eq!(next_calls.load(Ordering::SeqCst), 1);
        let st = shared.lock().unwrap_or_else(|e| e.into_inner());
        assert!(st.final_result.is_none());
    }
}
