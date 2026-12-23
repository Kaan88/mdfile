//! Production adapters over `mdshared_app::dirlist::CompactRead` and
//! `mdshared_app::dirwatch::DirWatcher`, wired to the process-wide [`NetServices`].
//!
//! - Production panes are constructed with [`real_pane_listing`] (returning [`RealPaneListing`]),
//!   which replaces [`AlwaysReachable`](super::AlwaysReachable) with the process-wide
//!   [`ReachabilityCache`].
//! - Both local and remote folder reads use [`CompactRead::start`] with the caller's [`BatchOptions`] and bounded
//!   backpressure. For remote folders (UNC shares and mapped network drives classified by
//!   [`NetServices`]), a per-server [`ServerPermit`] is acquired on the caller before spawning
//!   (failing fast with `WouldBlock` / [`ServerBusyError`](crate::net::ServerBusyError) when full)
//!   and moved into [`StreamHooks::on_worker_start`] alongside a thread-bound [`CancelScopeGuard`],
//!   so the slot stays held until the worker actually exits and `CancelSynchronousIo` targets
//!   that worker thread.
//! - Watcher registrations run on short-lived worker threads governed by the same process-wide
//!   [`ServerLimiter`](crate::net::ServerLimiter) and [`CancelSignal`].

use super::{
    FolderReader, FolderWatcher, PaneListing, PendingWatch, ReadHandle, ReaderEvent, ReaderId,
    WatchHandle, WatchInit, WatchOptions, WatchStart,
};
use crate::location::FolderPath;
use crate::net::{
    CancelScopeGuard, CancelSignal, NetServices, OpKind, PermitHandle, ReachabilityCache,
    ServerKey, ServerPermit,
};
use mdshared_app::dirlist::{
    BatchOptions, CompactEvent, CompactRead, CompactView, StreamHooks, ViewJob,
};
use mdshared_app::dirwatch::{DirWatcher, Signal};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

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
    real_pane_listing_held(net, HeldReads::default(), wake)
}

/// As [`real_pane_listing`]. `held` counts its share reads with those of the
/// owner's other listings.
pub fn real_pane_listing_held(
    net: &NetServices,
    held: HeldReads,
    wake: impl Fn() + Send + Sync + 'static,
) -> RealPaneListing {
    let wake: WakeFn = Arc::new(wake);
    let reader_wake = Arc::clone(&wake);
    let watcher_wake = wake;
    let mut reader = RealFolderReader::with_net(net.clone(), move || reader_wake());
    reader.held = held;
    let watcher = RealFolderWatcher::with_net(net.clone(), move || watcher_wake());
    PaneListing::with_reachability(reader, watcher, net.reachability().clone())
}

/// Share reads of one owner whose worker has not ended. A cancelled read counts
/// until then, because it still holds a permit of its server.
#[derive(Clone, Default)]
pub struct HeldReads(Arc<Mutex<Held>>);

#[derive(Default)]
struct Held {
    next_token: u64,
    reads: Vec<(u64, ServerKey, Option<ReaderId>)>,
}

impl HeldReads {
    /// The reads that hold a permit of `server`.
    pub fn reads(&self, server: &ServerKey) -> Vec<ReaderId> {
        let lane = server.lane();
        let held = self.lock();
        let of_server = held.reads.iter().filter(|(_, key, _)| *key == lane);
        of_server.filter_map(|(_, _, id)| *id).collect()
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn hold(&self, server: &ServerKey) -> HeldRead {
        let mut held = self.lock();
        let token = held.next_token;
        held.next_token += 1;
        held.reads.push((token, server.lane(), None));
        HeldRead(self.clone(), token)
    }

    /// The read has its id only once its worker runs, which may have ended.
    fn started(&self, token: u64, id: ReaderId) {
        let mut held = self.lock();
        if let Some(read) = held.reads.iter_mut().find(|read| read.0 == token) {
            read.2 = Some(id);
        }
    }
}

struct HeldRead(HeldReads, u64);

impl Drop for HeldRead {
    fn drop(&mut self) {
        self.0.lock().reads.retain(|read| read.0 != self.1);
    }
}

/// Production [`FolderReader`] backed by [`CompactRead::start`] (local) and
/// [`CompactRead::start`] (remote, with per-server concurrency permit and
/// worker-thread [`CancelScopeGuard`]).
#[derive(Clone)]
pub struct RealFolderReader {
    net: NetServices,
    wake: WakeFn,
    held: HeldReads,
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
            held: HeldReads::default(),
        }
    }

    /// Returns the shared [`NetServices`] used by this reader.
    pub fn net(&self) -> &NetServices {
        &self.net
    }

    fn start_remote_read(
        &self,
        path: &FolderPath,
        options: BatchOptions,
        view: CompactView,
        server_key: ServerKey,
    ) -> io::Result<RealReadHandle> {
        let (permit, permit_handle) = self
            .net
            .limiter()
            .try_acquire(Some(server_key.clone()), OpKind::FolderRead)
            .map_err(|busy| io::Error::new(io::ErrorKind::WouldBlock, busy))?;
        let held = self.held.hold(&server_key);
        let token = held.1;

        let cancel = CancelSignal::new();
        let worker_cancel = cancel.clone();
        let canceller = Arc::clone(self.net.canceller());
        let stream_wake = Arc::clone(&self.wake);
        let slot_wake = Arc::clone(&self.wake);

        // The hook closure runs on CompactRead's worker thread before any filesystem call,
        // and the returned !Send guard drops on that same worker thread on every exit path
        // (completion, error, cancel, drop, panic) before completion is published.
        // If spawning the worker thread fails, the closure (and its ServerPermit) drops
        // synchronously on the calling thread without running.
        let hooks = StreamHooks::new().on_worker_start(move || {
            let cancel_scope = worker_cancel.enter_scope(&*canceller);
            RemoteReadWorkerGuard {
                cancel_scope,
                permit: Some(permit),
                held: Some(held),
                wake: Some(slot_wake),
            }
        });

        let read = CompactRead::start(
            path.to_path_buf(),
            view,
            options,
            move || stream_wake(),
            hooks,
        )?;
        self.held.started(token, read.id().into());

        Ok(RealReadHandle {
            read,
            remote: Some(RemoteReadControl {
                cancel,
                permit_handle,
                done_or_cancelled: false,
            }),
        })
    }
}

impl FolderReader for RealFolderReader {
    type Read = RealReadHandle;

    fn prepare(&self, rows: &super::Snapshot, view: CompactView) -> io::Result<ViewJob> {
        let wake = self.wake.clone();
        match rows {
            super::Snapshot::Prepared(rows) => rows.prepare_view(view, move || wake()),
            #[cfg(test)]
            _ => unreachable!(),
        }
    }

    fn start_read(
        &mut self,
        path: &FolderPath,
        options: BatchOptions,
        view: CompactView,
    ) -> io::Result<Self::Read> {
        if let Some(server_key) = self.net.reachability().server_key_for_folder(path) {
            return self.start_remote_read(path, options, view, server_key);
        }
        let wake = Arc::clone(&self.wake);
        let read = CompactRead::start(
            path.to_path_buf(),
            view,
            options,
            move || wake(),
            StreamHooks::new(),
        )?;
        Ok(RealReadHandle { read, remote: None })
    }
}

/// Thread-bound (`!Send`) guard returned by [`StreamHooks::on_worker_start`] for remote reads.
///
/// Drops in explicit order on the worker thread on every exit path:
/// 1. [`CancelScopeGuard`] closes the thread cancel handle on the registering thread.
/// 2. [`ServerPermit`] releases the per-server concurrency slot, and the owner's
///    [`HeldReads`] forgets it.
/// 3. `wake` notifies callers that a remote server slot freed.
struct RemoteReadWorkerGuard {
    cancel_scope: Option<CancelScopeGuard>,
    permit: Option<ServerPermit>,
    held: Option<HeldRead>,
    wake: Option<WakeFn>,
}

impl Drop for RemoteReadWorkerGuard {
    fn drop(&mut self) {
        drop(self.cancel_scope.take());
        drop(self.permit.take());
        drop(self.held.take());
        if let Some(wake) = self.wake.take() {
            wake();
        }
    }
}

struct RemoteReadControl {
    cancel: CancelSignal,
    permit_handle: PermitHandle,
    done_or_cancelled: bool,
}

/// Active streaming [`CompactRead`] handle (local or net-guarded remote).
pub struct RealReadHandle {
    read: CompactRead,
    remote: Option<RemoteReadControl>,
}

impl RealReadHandle {
    fn cancel_inner(&mut self) {
        if let Some(remote) = self.remote.as_mut() {
            if remote.done_or_cancelled {
                self.read.cancel();
                return;
            }
            remote.done_or_cancelled = true;
            // 1. Move permit from active -> abandoned while keeping the cap slot held until worker exit.
            remote.permit_handle.mark_abandoned();
            // 2. Mark CompactRead cancelled and unblock any backpressure wait before interrupting OS I/O
            //    so the worker immediately observes cancellation on syscall abort.
            self.read.cancel();
            // 3. Request non-blocking CancelSynchronousIo on Windows where supported.
            let _ = remote.cancel.cancel();
        } else {
            self.read.cancel();
        }
    }
}

impl Drop for RealReadHandle {
    fn drop(&mut self) {
        if let Some(remote) = self.remote.as_mut()
            && !remote.done_or_cancelled
        {
            remote.done_or_cancelled = true;
            remote.permit_handle.mark_abandoned();
            self.read.cancel();
            let _ = remote.cancel.cancel();
        }
    }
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
                CompactEvent::Batch(id, entries) => Some(ReaderEvent::Batch {
                    id: id.into(),
                    entries,
                }),
                CompactEvent::Error(id, error) => Some(ReaderEvent::Error {
                    id: id.into(),
                    error,
                }),
                CompactEvent::Complete(id, result) => {
                    if let Some(remote) = &mut self.remote {
                        remote.done_or_cancelled = true;
                    }
                    Some(ReaderEvent::Complete {
                        id: id.into(),
                        result: result.map(super::Snapshot::Prepared),
                    })
                }
                _ => None,
            })
            .collect()
    }

    fn cancel(&mut self) {
        self.cancel_inner();
    }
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

                // The pane schedules compact recovery. A toolkit periodic baseline
                // would retain a second, full-path copy of the whole directory.
                let builder = DirWatcher::builder(folder).reconcile_interval(None);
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
    fn take(&mut self) -> Vec<Signal> {
        // Acknowledge before taking per DirWatcher's wake contract.
        self.watcher.woken();
        self.watcher.take()
    }
}
