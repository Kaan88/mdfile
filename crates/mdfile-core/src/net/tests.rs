use super::*;
use crate::listing::Snapshot;
use crate::listing::real::real_pane_listing;
use crate::listing::{
    FolderReader, FolderWatcher, ListingErrorKind, PaneListing, PanePhase, PendingWatch,
    ReadHandle, ReaderEvent, ReaderId, WatchHandle, WatchInit, WatchOptions, WatchStart,
};
use crate::location::{FolderPath, Location, PathRoot};
use mdshared_app::dirlist::{BatchOptions, CompactView, Entry, Kind, ViewJob};
use mdshared_app::dirwatch::Signal;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// --- Deterministic fake clock (zero wall-clock progression in unit tests) ---

static CLOCK_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

fn at_ms(ms: u64) -> Instant {
    *CLOCK_EPOCH + Duration::from_millis(ms)
}

fn at_secs(secs: u64) -> Instant {
    *CLOCK_EPOCH + Duration::from_secs(secs)
}

fn local_dir(segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::Drive('C'),
        segments.iter().map(|s| (*s).to_string()).collect(),
    ))
}

fn drive_dir(letter: char, segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::Drive(letter),
        segments.iter().map(|s| (*s).to_string()).collect(),
    ))
}

fn unc_dir(server: &str, share: &str, segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::unc(server, share),
        segments.iter().map(|s| (*s).to_string()).collect(),
    ))
}

// --- Fake SyncIoCanceller recording CancelSynchronousIo invocations ---------

#[derive(Clone, Default)]
struct FakeCanceller {
    captures: Arc<AtomicUsize>,
    cancels: Arc<AtomicUsize>,
    dropped_handles: Arc<AtomicUsize>,
    cancelled_threads: Arc<Mutex<Vec<ThreadId>>>,
}

impl FakeCanceller {
    fn capture_count(&self) -> usize {
        self.captures.load(Ordering::SeqCst)
    }

    fn cancel_count(&self) -> usize {
        self.cancels.load(Ordering::SeqCst)
    }

    fn dropped_count(&self) -> usize {
        self.dropped_handles.load(Ordering::SeqCst)
    }

    fn cancelled_threads(&self) -> Vec<ThreadId> {
        self.cancelled_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

struct FakeThreadHandle {
    owner_thread: ThreadId,
    cancels: Arc<AtomicUsize>,
    dropped_handles: Arc<AtomicUsize>,
    cancelled_threads: Arc<Mutex<Vec<ThreadId>>>,
}

impl ThreadIoCancel for FakeThreadHandle {
    fn cancel_synchronous_io(&self) -> CancelIoOutcome {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        self.cancelled_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.owner_thread);
        CancelIoOutcome::Cancelled
    }
}

impl Drop for FakeThreadHandle {
    fn drop(&mut self) {
        self.dropped_handles.fetch_add(1, Ordering::SeqCst);
    }
}

impl SyncIoCanceller for FakeCanceller {
    fn capture_current_thread(&self) -> Option<Box<dyn ThreadIoCancel>> {
        self.captures.fetch_add(1, Ordering::SeqCst);
        Some(Box::new(FakeThreadHandle {
            owner_thread: thread::current().id(),
            cancels: Arc::clone(&self.cancels),
            dropped_handles: Arc::clone(&self.dropped_handles),
            cancelled_threads: Arc::clone(&self.cancelled_threads),
        }))
    }
}

// --- Minimal fake reader/watcher for multi-pane reachability integration ----

#[derive(Default)]
struct StubReadState {
    events: VecDeque<ReaderEvent>,
    cancelled: bool,
}

#[derive(Clone)]
struct StubReadController {
    id: ReaderId,
    state: Rc<RefCell<StubReadState>>,
}

impl StubReadController {
    fn push_batch(&self, entries: Vec<Entry>) {
        self.state
            .borrow_mut()
            .events
            .push_back(ReaderEvent::FixtureBatch {
                id: self.id,
                entries,
            });
    }

    fn complete_ok(&self, entries: Vec<Entry>) {
        let result = Ok(Snapshot::fixture(entries, &CompactView::default()));
        self.state
            .borrow_mut()
            .events
            .push_back(ReaderEvent::Complete {
                id: self.id,
                result,
            });
    }
}

struct StubReadHandle {
    id: ReaderId,
    state: Rc<RefCell<StubReadState>>,
}

impl ReadHandle for StubReadHandle {
    fn id(&self) -> ReaderId {
        self.id
    }

    fn take_events(&mut self) -> Vec<ReaderEvent> {
        self.state.borrow_mut().events.drain(..).collect()
    }

    fn cancel(&mut self) {
        let mut s = self.state.borrow_mut();
        s.cancelled = true;
        s.events.clear();
    }
}

#[derive(Default)]
struct StubReader {
    next_id: u64,
    started: Vec<StubReadController>,
}

impl StubReader {
    fn start_count(&self) -> usize {
        self.started.len()
    }

    fn latest(&self) -> StubReadController {
        self.started.last().expect("read started").clone()
    }
}

impl FolderReader for StubReader {
    type Read = StubReadHandle;

    fn prepare(&self, _: &Snapshot, _: CompactView) -> io::Result<ViewJob> {
        Err(io::ErrorKind::WouldBlock.into())
    }

    fn start_read(
        &mut self,
        _path: &FolderPath,
        _options: BatchOptions,
        _view: CompactView,
    ) -> io::Result<Self::Read> {
        self.next_id += 1;
        let id = ReaderId::new(self.next_id);
        let state = Rc::new(RefCell::new(StubReadState::default()));
        self.started.push(StubReadController {
            id,
            state: Rc::clone(&state),
        });
        Ok(StubReadHandle { id, state })
    }
}

struct StubWatch;
impl WatchHandle for StubWatch {
    fn take(&mut self) -> Vec<Signal> {
        Vec::new()
    }
}

struct StubPendingWatch;
impl PendingWatch for StubPendingWatch {
    type Watch = StubWatch;

    fn poll_ready(&mut self) -> WatchStart<Self::Watch> {
        WatchStart::Ready(StubWatch)
    }

    fn is_in_flight(&self) -> bool {
        false
    }

    fn cancel(&mut self) {}
}

#[derive(Default)]
struct StubWatcher;
impl FolderWatcher for StubWatcher {
    type Watch = StubWatch;
    type Pending = StubPendingWatch;

    fn start_watch(
        &mut self,
        _path: &FolderPath,
        _options: WatchOptions,
    ) -> io::Result<WatchInit<Self::Pending>> {
        Ok(WatchInit::Started(StubPendingWatch))
    }
}

fn make_entry(folder: &Location, name: &str) -> Entry {
    let dir = folder.as_folder().expect("folder").to_path_buf();
    Entry {
        path: dir.join(name),
        name: name.to_string(),
        kind: Kind::File,
        size: 64,
        modified: None,
        created: None,
        hidden: false,
    }
}

// --- Reachability cache tests -----------------------------------------------

#[test]
fn unc_reachability_is_case_insensitive_30s_window_and_clears_on_success() {
    let cache = ReachabilityCache::unc_only();
    let media = unc_dir("NAS", "Media", &["Movies"]);
    let docs = unc_dir("nas", "Docs", &[]);
    let other = unc_dir("backup", "Archive", &[]);

    assert_eq!(cache.server_key(&media), Some(ServerKey::unc("nas")));
    assert_eq!(cache.server_key(&docs), Some(ServerKey::unc("nas")));
    assert!(cache.check_location(&media, at_secs(0)).is_none());

    // Timeout at t = 15 s marks server "unc:nas" unreachable until t = 45 s.
    cache.record_timeout_location(&media, at_secs(15));
    let entry = cache
        .check_location(&docs, at_secs(15))
        .expect("other share on same server must be unreachable");
    assert_eq!(entry.server, ServerKey::unc("nas"));
    assert_eq!(entry.until, at_secs(45));
    assert_eq!(entry.remaining(at_secs(20)), Duration::from_secs(25));

    // Unrelated server is unaffected.
    assert!(cache.check_location(&other, at_secs(20)).is_none());

    // Still unreachable 1 ms before the 30 s expiry.
    assert!(cache.check_location(&docs, at_ms(44_999)).is_some());

    // At exactly 30 s elapsed (t = 45.000 s), window expires and allows retry.
    assert!(cache.check_location(&docs, at_secs(45)).is_none());
    assert_eq!(cache.active_unreachable_count(at_secs(45)), 0);

    // Timeout again at t = 50 s: a success from an operation admitted BEFORE the timeout
    // MUST NOT clear the 30 s window; only an operation admitted AFTER the timeout may clear it.
    let pre_timeout_stamp = cache.stamp_location(&docs, at_secs(49));
    cache.record_timeout_location(&media, at_secs(50));
    assert!(cache.check_location(&docs, at_secs(55)).is_some());
    assert!(
        !cache.record_reachable_location(&docs, pre_timeout_stamp, at_secs(56)),
        "pre-timeout operation success must not clear newer 30 s unreachable window"
    );
    assert!(cache.check_location(&media, at_secs(56)).is_some());

    // A fresh operation stamped AFTER the timeout (at t = 57 s) clears the mark on success.
    let post_timeout_stamp = cache.stamp_location(&docs, at_secs(57));
    assert!(cache.record_reachable_location(&docs, post_timeout_stamp, at_secs(58)));
    assert!(cache.check_location(&media, at_secs(58)).is_none());
}

#[test]
fn mapped_drive_classifier_shares_server_key_with_direct_unc_and_updates_dynamically() {
    let drives = MappedDriveTable::new();
    assert!(drives.set_mapped_unc_path('z', r"\\NAS\Media"));
    assert!(drives.set_mapped_unc_path('X', r"\\?\UNC\nas\Backup"));
    drives.set_remote_unknown('y');
    assert!(!drives.set_mapped_unc_path('W', r"C:\Local"));

    let cache = ReachabilityCache::new(Arc::new(drives.clone()));
    let z_path = drive_dir('Z', &["Photos"]);
    let x_path = drive_dir('X', &[]);
    let unc_path = unc_dir("NAS", "Docs", &[]);
    let y_path = drive_dir('Y', &["Data"]);
    let c_path = local_dir(&["Users"]);

    assert!(cache.is_remote(&z_path));
    assert!(cache.is_remote(&x_path));
    assert!(cache.is_remote(&y_path));
    assert!(!cache.is_remote(&c_path));

    // Z:, X:, and \\NAS\Docs all resolve to the exact same canonical server key "unc:nas".
    assert_eq!(cache.remote_key(&z_path).as_deref(), Some("unc:nas"));
    assert_eq!(cache.remote_key(&x_path).as_deref(), Some("unc:nas"));
    assert_eq!(cache.remote_key(&unc_path).as_deref(), Some("unc:nas"));
    // Unknown-target network drive falls back to "drive:Y".
    assert_eq!(cache.remote_key(&y_path).as_deref(), Some("drive:Y"));
    assert_eq!(cache.remote_key(&c_path), None);

    // Timeout on Z:\Photos marks X:\ and \\NAS\Docs unreachable too, but not Y:\ or C:\.
    let pre_timeout_unc = cache.stamp_location(&unc_path, at_secs(9));
    cache.record_timeout_location(&z_path, at_secs(10));
    assert!(cache.check(&x_path, at_secs(12)).is_some());
    assert!(cache.check(&unc_path, at_secs(12)).is_some());
    assert!(cache.check(&y_path, at_secs(12)).is_none());
    assert!(cache.check(&c_path, at_secs(12)).is_none());

    // Earlier-admitted operation on \\NAS\Docs does NOT clear Z:\ or X:\.
    assert!(!cache.record_reachable_location(&unc_path, pre_timeout_unc, at_secs(12)));
    assert!(cache.check(&z_path, at_secs(12)).is_some());
    assert!(cache.check(&x_path, at_secs(12)).is_some());

    // Post-timeout success on \\NAS\Docs clears Z:\ and X:\ immediately.
    let post_timeout_unc = cache.stamp_location(&unc_path, at_secs(13));
    assert!(cache.record_reachable_location(&unc_path, post_timeout_unc, at_secs(13)));
    assert!(cache.check(&z_path, at_secs(13)).is_none());
    assert!(cache.check(&x_path, at_secs(13)).is_none());

    // Local drive timeout is ignored (never blocks C:\).
    cache.record_timeout_location(&c_path, at_secs(20));
    assert!(cache.check(&c_path, at_secs(20)).is_none());

    // Dynamic volume disconnect/remap updates classification immediately.
    drives.remove_drive('Z');
    assert!(!cache.is_remote(&z_path));
    assert_eq!(cache.remote_key(&z_path), None);
}

#[test]
fn reachability_cache_is_shared_process_wide_across_panes_and_completion() {
    let net = NetServices::default();
    let mut pane_a = PaneListing::with_reachability(
        StubReader::default(),
        StubWatcher,
        net.reachability().clone(),
    );
    let mut pane_b = PaneListing::with_reachability(
        StubReader::default(),
        StubWatcher,
        net.reachability().clone(),
    );
    let mut completion = OpSlot::<io::Result<Vec<String>>>::new();

    let share_a = unc_dir("deadbox", "shareA", &[]);
    let share_b = unc_dir("DEADBOX", "shareB", &[]);

    // Pane A times out at 15 s.
    pane_a.navigate(share_a.clone(), at_secs(0));
    assert_eq!(pane_a.reader().start_count(), 1);
    pane_a.tick(at_secs(15));
    assert!(matches!(
        pane_a.phase(),
        PanePhase::Failed(err) if err.kind == ListingErrorKind::TimedOut
    ));

    // Pane B navigating to a different share on the SAME host fails immediately without starting a read!
    pane_b.navigate(share_b.clone(), at_secs(16));
    assert_eq!(pane_b.reader().start_count(), 0);
    assert!(matches!(
        pane_b.phase(),
        PanePhase::Failed(err) if err.kind == ListingErrorKind::Unreachable
    ));

    // Completion lookup on the SAME host is also short-circuited immediately!
    let err = completion
        .prepare(
            &net,
            share_b.clone(),
            OpKind::Completion,
            None,
            at_secs(20),
            None,
        )
        .err()
        .expect("completion must short-circuit within 30 s");
    assert!(matches!(err, StartOpError::Unreachable(_)));

    // After 30 s expires (t = 45 s), Pane B probes and succeeds -> clears cache for everyone.
    pane_b.retry(at_secs(45));
    assert_eq!(pane_b.reader().start_count(), 1);
    pane_b
        .reader()
        .latest()
        .complete_ok(vec![make_entry(&share_b, "recovered.txt")]);
    pane_b.poll(at_ms(45_020));
    assert_eq!(pane_b.phase(), &PanePhase::Ready { location: share_b });

    // Now Pane A and completion both succeed immediately.
    pane_a.retry(at_secs(46));
    assert_eq!(pane_a.reader().start_count(), 2);
    assert!(pane_a.phase().is_loading());
}

// --- Per-server cap, lane isolation, abandon, CancelSynchronousIo, recovery -

#[test]
fn per_server_cap_isolates_dead_server_and_counts_abandoned_workers_until_return() {
    let canceller = FakeCanceller::default();
    let config = NetConfig {
        max_ops_per_server: 2,
        max_total_remote_ops: 4,
        max_local_ops: 2,
        ..NetConfig::default()
    };
    let net = NetServices::new(
        config,
        Arc::new(UncOnlyClassifier),
        Arc::new(canceller.clone()),
    );

    let dead_a = unc_dir("dead", "a", &[]);
    let dead_b = unc_dir("DEAD", "b", &[]);
    let dead_c = unc_dir("dead", "c", &[]);
    let healthy = unc_dir("good", "share", &[]);
    let local = local_dir(&["Work"]);
    let dead_key = ServerKey::unc("dead");

    let woke_count = Arc::new(AtomicUsize::new(0));
    let wake_fn = {
        let woke = Arc::clone(&woke_count);
        Arc::new(move || {
            woke.fetch_add(1, Ordering::SeqCst);
        }) as Arc<dyn Fn() + Send + Sync>
    };

    // 1. Start op 1 on \\dead\a at t = 0 with a 5 s deadline (fake worker enters cancel scope).
    let (mut op1, worker1) = net
        .prepare_op::<io::Result<&'static str>>(
            dead_a.clone(),
            OpKind::Stat,
            OpGeneration::new(1),
            Some(Duration::from_secs(5)),
            at_secs(0),
            Some(Arc::clone(&wake_fn)),
        )
        .expect("op 1 admitted");
    let scope1 = worker1
        .enter_cancel_scope(&canceller)
        .expect("worker 1 enters cancel scope");
    assert_eq!(canceller.capture_count(), 1);
    assert_eq!(
        net.limiter().usage(&dead_key),
        ServerUsage {
            active_ops: 1,
            abandoned_ops: 0,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );

    // Just before deadline: still Pending, no CancelSynchronousIo yet.
    assert!(matches!(op1.poll_io(at_ms(4_999)), OpPoll::Pending));
    assert_eq!(canceller.cancel_count(), 0);

    // 2. At t = 5 s: deadline passes -> op 1 is abandoned, CancelSynchronousIo fires,
    //    host marked unreachable for 30 s (until t = 35 s), AND slot stays occupied until worker1 returns!
    let poll_at_deadline = op1.poll_io(at_secs(5));
    assert!(matches!(
        poll_at_deadline,
        OpPoll::TimedOut {
            cancel_outcome: CancelIoOutcome::Cancelled
        }
    ));
    assert_eq!(canceller.cancel_count(), 1);
    assert!(worker1.is_cancelled());
    assert!(op1.is_worker_in_flight());
    assert!(
        net.reachability()
            .check_location(&dead_b, at_secs(6))
            .is_some()
    );
    assert_eq!(
        net.limiter().usage(&dead_key),
        ServerUsage {
            active_ops: 0,
            abandoned_ops: 1,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );

    // 3. Another server and local operations are completely unaffected by the dead server.
    let (mut good_op, good_worker) = net
        .prepare_op::<io::Result<&'static str>>(
            healthy.clone(),
            OpKind::Stat,
            OpGeneration::new(1),
            None,
            at_secs(6),
            None,
        )
        .expect("healthy server admitted");
    let (mut local_op, local_worker) = net
        .prepare_op::<io::Result<&'static str>>(
            local.clone(),
            OpKind::Stat,
            OpGeneration::new(1),
            None,
            at_secs(6),
            None,
        )
        .expect("local op admitted");
    good_worker.finish(Ok("good"));
    local_worker.finish(Ok("local"));
    assert!(matches!(
        good_op.poll_io(at_secs(6)),
        OpPoll::Completed(Ok("good"))
    ));
    assert!(matches!(
        local_op.poll_io(at_secs(6)),
        OpPoll::Completed(Ok("local"))
    ));

    // 4. At t = 35 s (30 s window expires): worker1 is STILL hung (1 abandoned slot held).
    //    Op 2 on \\DEAD\b takes slot 2/2; op 3 on \\dead\c MUST fail fast with Busy!
    let (mut op2, worker2) = net
        .prepare_op::<io::Result<&'static str>>(
            dead_b.clone(),
            OpKind::Completion,
            OpGeneration::new(2),
            Some(Duration::from_secs(2)),
            at_secs(35),
            None,
        )
        .expect("op 2 takes slot 2/2");
    assert_eq!(
        net.limiter().usage(&dead_key),
        ServerUsage {
            active_ops: 1,
            abandoned_ops: 1,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );

    let busy_err = net
        .prepare_op::<io::Result<&'static str>>(
            dead_c.clone(),
            OpKind::FolderRead,
            OpGeneration::new(3),
            None,
            at_secs(35),
            None,
        )
        .err()
        .expect("op 3 must fail fast when cap (1 active + 1 abandoned == 2) is full");
    match busy_err {
        StartOpError::Busy(busy) => {
            assert_eq!(busy.server, Some(dead_key.clone()));
            assert_eq!(busy.in_flight, 2);
            assert_eq!(busy.abandoned, 1);
            assert_eq!(busy.limit, 2);
        }
        other => panic!("expected StartOpError::Busy, got {other:?}"),
    }

    // 5. Worker 1 finally returns late after abandonment: scope closes thread handle,
    //    late result is dropped, abandoned slot frees, and wake fires.
    let wakes_before = woke_count.load(Ordering::SeqCst);
    drop(scope1);
    assert_eq!(canceller.dropped_count(), 1);
    worker1.finish(Ok("stale-result-must-be-dropped"));
    assert_eq!(woke_count.load(Ordering::SeqCst), wakes_before + 1);
    assert!(!op1.is_worker_in_flight());
    assert!(matches!(op1.poll_io(at_secs(36)), OpPoll::Abandoned));
    assert_eq!(
        net.limiter().usage(&dead_key),
        ServerUsage {
            active_ops: 1,
            abandoned_ops: 0,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );

    // 6. Op 2 recovers and succeeds -> releases slot and clears reachability cache.
    worker2.finish(Ok("recovered"));
    assert!(matches!(
        op2.poll_io(at_secs(36)),
        OpPoll::Completed(Ok("recovered"))
    ));
    assert_eq!(net.limiter().usage(&dead_key), ServerUsage::default());
    assert!(
        net.reachability()
            .check_location(&dead_a, at_secs(36))
            .is_none()
    );
}

#[test]
fn global_remote_cap_bounds_many_dead_servers_without_starving_local_lane() {
    let config = NetConfig {
        max_ops_per_server: 2,
        max_total_remote_ops: 3,
        max_local_ops: 2,
        ..NetConfig::default()
    };
    let net = NetServices::new(
        config,
        Arc::new(UncOnlyClassifier),
        Arc::new(NoopSyncIoCanceller),
    );

    let (p1, _h1) = net
        .acquire(&unc_dir("s1", "a", &[]), OpKind::Stat, at_secs(0))
        .expect("s1");
    let (_p2, _h2) = net
        .acquire(&unc_dir("s2", "a", &[]), OpKind::Stat, at_secs(0))
        .expect("s2");
    let (_p3, _h3) = net
        .acquire(&unc_dir("s3", "a", &[]), OpKind::Stat, at_secs(0))
        .expect("s3");
    assert_eq!(net.limiter().total_remote_ops(), 3);

    // 4th distinct remote server hits the global remote cap (server: None).
    let err = net
        .acquire(&unc_dir("s4", "a", &[]), OpKind::Stat, at_secs(0))
        .err()
        .expect("global remote cap must reject 4th server");
    assert!(matches!(
        err,
        StartOpError::Busy(ServerBusyError {
            server: None,
            in_flight: 3,
            limit: 3,
            ..
        })
    ));

    // Local lane is completely separate and still admits up to max_local_ops (2).
    let (_l1, _) = net
        .acquire(&local_dir(&["A"]), OpKind::Stat, at_secs(0))
        .expect("local 1");
    let (_l2, _) = net
        .acquire(&local_dir(&["B"]), OpKind::Stat, at_secs(0))
        .expect("local 2");
    assert_eq!(net.limiter().local_ops(), 2);
    assert!(matches!(
        net.acquire(&local_dir(&["C"]), OpKind::Stat, at_secs(0)),
        Err(StartOpError::Busy(ServerBusyError {
            server: None,
            in_flight: 2,
            limit: 2,
            ..
        }))
    ));

    // Dropping one remote permit frees a global remote slot.
    drop(p1);
    assert_eq!(net.limiter().total_remote_ops(), 2);
    assert!(
        net.acquire(&unc_dir("s4", "a", &[]), OpKind::Stat, at_secs(0))
            .is_ok()
    );
}

#[test]
fn op_slot_drops_superseded_generation_and_triggers_cancel_without_marking_unreachable() {
    let canceller = FakeCanceller::default();
    let net = NetServices::new(
        NetConfig::default(),
        Arc::new(UncOnlyClassifier),
        Arc::new(canceller.clone()),
    );
    let mut slot = OpSlot::<io::Result<String>>::new();

    let loc1 = unc_dir("nas", "a", &[]);
    let loc2 = unc_dir("nas", "b", &[]);

    // Start gen 1 completion lookup; worker enters cancel scope.
    let (gen1, w1) = slot
        .prepare(&net, loc1.clone(), OpKind::Completion, None, at_ms(0), None)
        .expect("gen 1");
    let scope1 = w1.enter_cancel_scope(&canceller).expect("scope 1");
    assert_eq!(gen1.get(), 1);
    assert_eq!(
        slot.next_deadline(),
        Some(at_ms(0) + DEFAULT_COMPLETION_DEADLINE)
    );

    // User keeps typing: gen 2 supersedes gen 1 -> gen 1 is cancelled (CancelSynchronousIo)
    // WITHOUT marking "unc:nas" unreachable.
    let (gen2, w2) = slot
        .prepare(
            &net,
            loc2.clone(),
            OpKind::Completion,
            None,
            at_ms(50),
            None,
        )
        .expect("gen 2");
    assert_eq!(gen2.get(), 2);
    assert_eq!(canceller.cancel_count(), 1);
    assert!(w1.is_cancelled());
    assert!(
        net.reachability()
            .check_location(&loc1, at_ms(50))
            .is_none()
    );

    // Worker 1 finishes late: its output is discarded and never surfaces from slot.poll_io().
    drop(scope1);
    w1.finish(Ok("stale".into()));
    assert!(matches!(slot.poll_io(at_ms(60)), SlotPoll::Pending));

    // Worker 2 finishes cleanly and is delivered with gen2.
    w2.finish(Ok("fresh".into()));
    match slot.poll_io(at_ms(70)) {
        SlotPoll::Ready(g, Ok(val)) => {
            assert_eq!(g, gen2);
            assert_eq!(val, "fresh");
        }
        other => panic!("expected SlotPoll::Ready(gen2, Ok), got {other:?}"),
    }
    assert!(!slot.is_pending());
    assert_eq!(slot.next_deadline(), None);
}

#[test]
fn retired_mapping_epochs_are_bounded_even_when_old_timeouts_arrive_last() {
    let cache = ReachabilityCache::unc_only();
    let now = Instant::now();
    for i in 1..=1000 {
        cache.record_timeout_server(&ServerKey::mapping('Z', i), now)
    }
    let current = ServerKey::mapping('Z', 1000);
    let stale = ServerKey::mapping('Z', 1);
    cache.record_timeout_server(&stale, now);
    assert!(cache.check_server(&current, now).is_some());
    assert_eq!(cache.active_unreachable_count(now), 1);
    cache.prune_expired(now + UNREACHABLE_TTL);
    assert!(cache.state.lock().unwrap().epochs.len() <= 1);
    cache.record_timeout_server(&stale, now + UNREACHABLE_TTL);
    assert!(
        cache
            .check_server(&current, now + UNREACHABLE_TTL)
            .is_none()
    );
}

#[test]
fn poll_io_only_marks_unreachable_on_timeout_or_network_errors() {
    let net = NetServices::default();
    let loc = unc_dir("nas", "docs", &[]);

    // Ordinary NotFound does NOT mark the server unreachable.
    let (mut op_nf, w_nf) = net
        .prepare_op::<io::Result<()>>(
            loc.clone(),
            OpKind::Stat,
            OpGeneration::new(1),
            None,
            at_secs(0),
            None,
        )
        .expect("stat");
    w_nf.finish(Err(io::Error::new(io::ErrorKind::NotFound, "missing")));
    assert!(matches!(
        op_nf.poll_io(at_secs(1)),
        OpPoll::Completed(Err(_))
    ));
    assert!(
        net.reachability()
            .check_location(&loc, at_secs(1))
            .is_none()
    );

    // NetworkUnreachable DOES mark the server unreachable for 30 s.
    let (mut op_net, w_net) = net
        .prepare_op::<io::Result<()>>(
            loc.clone(),
            OpKind::Stat,
            OpGeneration::new(2),
            None,
            at_secs(2),
            None,
        )
        .expect("stat 2");
    w_net.finish(Err(io::Error::new(
        io::ErrorKind::HostUnreachable,
        "no route to host",
    )));
    assert!(matches!(
        op_net.poll_io(at_secs(3)),
        OpPoll::Completed(Err(_))
    ));
    let entry = net
        .reachability()
        .check_location(&loc, at_secs(3))
        .expect("HostUnreachable must mark server unreachable");
    assert_eq!(entry.until, at_secs(33));
}

#[test]
fn real_pane_listing_fails_fast_with_busy_when_server_cap_is_saturated() {
    let config = NetConfig {
        max_ops_per_server: 1,
        ..NetConfig::default()
    };
    let net = NetServices::new(
        config,
        Arc::new(UncOnlyClassifier),
        Arc::new(NoopSyncIoCanceller),
    );
    let share = unc_dir("nas", "media", &[]);

    // Hold the single permit for "unc:nas" to simulate a stuck worker thread.
    let (held_permit, held_handle) = net
        .acquire(&share, OpKind::FolderRead, at_secs(0))
        .expect("first permit");
    held_handle.mark_abandoned();

    let mut pane = real_pane_listing(&net, || {});
    pane.navigate(share.clone(), at_secs(1));

    // Must fail fast with ListingErrorKind::Busy (zero threads spawned) and NOT mark host unreachable.
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::Busy);
            assert!(err.offer_network_settings);
            assert!(
                err.system_message
                    .as_deref()
                    .is_some_and(|m| m.contains("busy"))
            );
        }
        other => panic!("expected Failed(Busy), got {other:?}"),
    }
    assert!(
        net.reachability()
            .check_location(&share, at_secs(1))
            .is_none(),
        "busy rejection must not falsely mark the server unreachable"
    );

    drop(held_permit);
    assert_eq!(net.limiter().in_flight_ops(&ServerKey::unc("nas")), 0);
}

#[test]
fn start_op_runs_real_worker_thread_and_releases_permit_on_completion() {
    let net = NetServices::default();
    let woke = Arc::new(AtomicBool::new(false));
    let woke_worker = Arc::clone(&woke);
    let now = Instant::now();

    let mut pending = net
        .start_op(
            local_dir(&["Fast"]),
            OpKind::Stat,
            OpGeneration::new(1),
            Some(Duration::from_secs(5)),
            now,
            move || woke_worker.store(true, Ordering::Release),
            |_cancel| io::Result::Ok(42usize),
        )
        .expect("start_op");

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got = None;
    while Instant::now() < deadline {
        if let OpPoll::Completed(res) = pending.poll_io(Instant::now()) {
            got = Some(res.expect("ok"));
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(got, Some(42));
    assert!(woke.load(Ordering::Acquire));
    assert_eq!(net.limiter().local_ops(), 0);
}

// --- Review finding regression tests ----------------------------------------

#[test]
fn earlier_admitted_pane_batch_and_completion_do_not_clear_newer_timeout_window() {
    let net = NetServices::default();
    let mut pane_a = PaneListing::with_reachability(
        StubReader::default(),
        StubWatcher,
        net.reachability().clone(),
    );
    let mut pane_b = PaneListing::with_reachability(
        StubReader::default(),
        StubWatcher,
        net.reachability().clone(),
    );
    let mut pane_c = PaneListing::with_reachability(
        StubReader::default(),
        StubWatcher,
        net.reachability().clone(),
    );

    let share_a = unc_dir("nas", "shareA", &[]);
    let share_b = unc_dir("NAS", "shareB", &[]);
    let share_c = unc_dir("nas", "shareC", &[]);

    // Pane A admitted at t = 0 s; Pane B admitted earlier at t = 5 s on the same server.
    pane_a.navigate(share_a.clone(), at_secs(0));
    pane_b.navigate(share_b.clone(), at_secs(5));
    let read_b = pane_b.reader().latest();

    // Pane A times out at t = 15 s -> marks "unc:nas" unreachable until t = 45 s.
    pane_a.tick(at_secs(15));
    assert!(matches!(
        pane_a.phase(),
        PanePhase::Failed(err) if err.kind == ListingErrorKind::TimedOut
    ));
    let mark = net
        .reachability()
        .check_location(&share_c, at_secs(15))
        .expect("unc:nas must be unreachable after Pane A timeout");
    assert_eq!(mark.until, at_secs(45));

    // Pane B (admitted at t = 5 s) drains a successful batch at t = 16 s -> MUST NOT clear A's 30 s window.
    read_b.push_batch(vec![make_entry(&share_b, "b1.txt")]);
    pane_b.poll(at_secs(16));
    assert!(matches!(pane_b.phase(), PanePhase::Streaming { .. }));
    assert!(
        net.reachability()
            .check_location(&share_c, at_secs(16))
            .is_some(),
        "earlier-admitted batch must not clear newer timeout window"
    );

    // Pane B completes Ok at t = 17 s -> STILL MUST NOT clear A's 30 s window.
    read_b.complete_ok(vec![make_entry(&share_b, "b1.txt")]);
    pane_b.poll(at_secs(17));
    assert!(
        net.reachability()
            .check_location(&share_c, at_secs(17))
            .is_some(),
        "earlier-admitted completion must not clear newer timeout window"
    );

    // Pane C navigates at t = 18 s -> MUST short-circuit immediately without starting a read!
    pane_c.navigate(share_c.clone(), at_secs(18));
    assert_eq!(pane_c.reader().start_count(), 0);
    assert!(matches!(
        pane_c.phase(),
        PanePhase::Failed(err) if err.kind == ListingErrorKind::Unreachable
    ));

    // Also verify PendingOp::poll_io admitted before a timeout does not clear the timeout mark.
    let net2 = NetServices::default();
    let (mut op_early, worker_early) = net2
        .prepare_op::<io::Result<&'static str>>(
            share_b.clone(),
            OpKind::Stat,
            OpGeneration::new(1),
            Some(Duration::from_secs(20)),
            at_secs(0),
            None,
        )
        .expect("early op admitted");
    let (mut op_timeout, _worker_timeout) = net2
        .prepare_op::<io::Result<&'static str>>(
            share_a.clone(),
            OpKind::Stat,
            OpGeneration::new(2),
            Some(Duration::from_secs(5)),
            at_secs(0),
            None,
        )
        .expect("second op admitted");
    assert!(matches!(
        op_timeout.poll_io(at_secs(5)),
        OpPoll::TimedOut { .. }
    ));
    worker_early.finish(Ok("stale-ok"));
    assert!(matches!(
        op_early.poll_io(at_secs(6)),
        OpPoll::Completed(Ok("stale-ok"))
    ));
    assert!(
        net2.reachability()
            .check_location(&share_c, at_secs(6))
            .is_some(),
        "earlier-admitted PendingOp::poll_io Ok must not clear newer timeout window"
    );

    // At t = 45 s (30 s window expired), Pane C is admitted and succeeds cleanly.
    pane_c.retry(at_secs(45));
    assert_eq!(pane_c.reader().start_count(), 1);
    pane_c
        .reader()
        .latest()
        .complete_ok(vec![make_entry(&share_c, "c1.txt")]);
    pane_c.poll(at_ms(45_020));
    assert_eq!(pane_c.phase(), &PanePhase::Ready { location: share_c });
}

#[test]
fn cancel_scope_guard_is_not_send_or_sync_and_rejects_overlapping_scopes() {
    // Compile-time check that CancelScopeGuard is !Send and !Sync: if CancelScopeGuard
    // implemented Send or Sync, the blanket impl method would cause an ambiguity error.
    trait NotSendFallback {
        fn assert_not_send() {}
    }
    impl<T: ?Sized> NotSendFallback for T {}
    struct SendProbe<T: ?Sized>(std::marker::PhantomData<T>);
    impl<T: Send + ?Sized> SendProbe<T> {
        #[allow(dead_code)]
        fn assert_not_send() {}
    }
    trait NotSyncFallback {
        fn assert_not_sync() {}
    }
    impl<T: ?Sized> NotSyncFallback for T {}
    struct SyncProbe<T: ?Sized>(std::marker::PhantomData<T>);
    impl<T: Sync + ?Sized> SyncProbe<T> {
        #[allow(dead_code)]
        fn assert_not_sync() {}
    }
    SendProbe::<CancelScopeGuard>::assert_not_send();
    SyncProbe::<CancelScopeGuard>::assert_not_sync();

    let canceller = FakeCanceller::default();
    let signal = CancelSignal::new();
    let main_tid = thread::current().id();

    let guard1 = signal
        .try_enter_scope(&canceller)
        .expect("first scope enters");
    assert_eq!(guard1.thread_id(), main_tid);
    assert_eq!(signal.active_scope_thread(), Some(main_tid));
    assert_eq!(canceller.capture_count(), 1);

    // Overlapping scope on the SAME thread is rejected without capturing another handle.
    assert_eq!(
        signal.try_enter_scope(&canceller).err(),
        Some(EnterScopeError::ScopeAlreadyActive)
    );
    assert!(signal.enter_scope(&canceller).is_none());
    assert_eq!(canceller.capture_count(), 1);
    assert_eq!(signal.active_scope_thread(), Some(main_tid));

    // Overlapping scope from ANOTHER thread is also rejected without disturbing guard1.
    let signal_other = signal.clone();
    let canceller_other = canceller.clone();
    let other_result = thread::spawn(move || {
        let res = signal_other.try_enter_scope(&canceller_other);
        res.err()
    })
    .join()
    .expect("join helper thread");
    assert_eq!(other_result, Some(EnterScopeError::ScopeAlreadyActive));
    assert_eq!(canceller.capture_count(), 1);
    assert_eq!(signal.active_scope_thread(), Some(main_tid));

    // Cancelling targets ONLY guard1's registering thread.
    assert_eq!(signal.cancel(), CancelIoOutcome::Cancelled);
    assert_eq!(canceller.cancelled_threads(), vec![main_tid]);

    // Dropping guard1 clears active_scope and closes handle 1.
    drop(guard1);
    assert_eq!(signal.active_scope_thread(), None);
    assert_eq!(canceller.dropped_count(), 1);

    // Entry on a cancelled signal fails with AlreadyCancelled.
    assert_eq!(
        signal.try_enter_scope(&canceller).err(),
        Some(EnterScopeError::AlreadyCancelled)
    );

    // Sequential non-overlapping scopes on a fresh non-cancelled signal succeed cleanly.
    let signal2 = CancelSignal::new();
    {
        let g = signal2.try_enter_scope(&canceller).expect("scope a");
        assert_eq!(g.thread_id(), main_tid);
    }
    assert_eq!(signal2.active_scope_thread(), None);
    {
        let g = signal2.try_enter_scope(&canceller).expect("scope b");
        assert_eq!(g.thread_id(), main_tid);
    }
    assert_eq!(signal2.active_scope_thread(), None);
}

// --- Deterministic fake blocking worker tests (Finding 5, zero network) -----

struct BlockedWorkerControl {
    worker_tid: ThreadId,
    release_tx: std::sync::mpsc::SyncSender<()>,
    exited_rx: std::sync::mpsc::Receiver<()>,
}

impl BlockedWorkerControl {
    fn release_and_wait(self) {
        let _ = self.release_tx.send(());
        self.exited_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("released worker must exit promptly");
    }
}

struct BlockingFakeReadHandle {
    id: ReaderId,
    cancel: CancelSignal,
    permit_handle: PermitHandle,
    shared: Arc<Mutex<BlockingFakeReadShared>>,
    done_or_cancelled: bool,
}

struct BlockingFakeReadShared {
    events: Vec<ReaderEvent>,
    cancelled: bool,
}

impl BlockingFakeReadHandle {
    fn cancel_inner(&mut self) {
        if self.done_or_cancelled {
            return;
        }
        self.done_or_cancelled = true;
        self.permit_handle.mark_abandoned();
        let _ = self.cancel.cancel();
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        st.cancelled = true;
        st.events.clear();
    }
}

impl Drop for BlockingFakeReadHandle {
    fn drop(&mut self) {
        self.cancel_inner();
    }
}

impl ReadHandle for BlockingFakeReadHandle {
    fn id(&self) -> ReaderId {
        self.id
    }

    fn take_events(&mut self) -> Vec<ReaderEvent> {
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if st.cancelled {
            st.events.clear();
            return Vec::new();
        }
        self.done_or_cancelled = !st.events.is_empty();
        std::mem::take(&mut st.events)
    }

    fn cancel(&mut self) {
        self.cancel_inner();
    }
}

/// Deterministic `FolderReader` using real OS threads that block on a channel until released
/// (for remote folders) and complete immediately (for local folders), wired to `NetServices`.
struct BlockingFakeReader {
    net: NetServices,
    next_id: u64,
    blocked: Vec<BlockedWorkerControl>,
}

impl BlockingFakeReader {
    fn new(net: NetServices) -> Self {
        Self {
            net,
            next_id: 1,
            blocked: Vec::new(),
        }
    }

    fn take_latest_blocked(&mut self) -> BlockedWorkerControl {
        self.blocked.pop().expect("blocked worker recorded")
    }
}

impl FolderReader for BlockingFakeReader {
    type Read = BlockingFakeReadHandle;

    fn prepare(&self, _: &Snapshot, _: CompactView) -> io::Result<ViewJob> {
        Err(io::ErrorKind::WouldBlock.into())
    }

    fn start_read(
        &mut self,
        path: &FolderPath,
        _options: BatchOptions,
        _view: CompactView,
    ) -> io::Result<Self::Read> {
        let id = ReaderId::new(self.next_id);
        self.next_id += 1;

        let server_key = self.net.reachability().server_key_for_folder(path);
        let (permit, permit_handle) = self
            .net
            .limiter()
            .try_acquire(server_key.clone(), OpKind::FolderRead)
            .map_err(|busy| io::Error::new(io::ErrorKind::WouldBlock, busy))?;

        let cancel = CancelSignal::new();
        let shared = Arc::new(Mutex::new(BlockingFakeReadShared {
            events: Vec::new(),
            cancelled: false,
        }));

        if server_key.is_none() {
            // Local folder completes immediately without blocking.
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            st.events.push(ReaderEvent::Complete {
                id,
                result: Ok(Snapshot::fixture(vec![], &CompactView::default())),
            });
            drop(st);
            drop(permit);
            return Ok(BlockingFakeReadHandle {
                id,
                cancel,
                permit_handle,
                shared,
                done_or_cancelled: false,
            });
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel::<ThreadId>(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (exited_tx, exited_rx) = std::sync::mpsc::sync_channel::<()>(1);

        let worker_cancel = cancel.clone();
        let canceller = Arc::clone(self.net.canceller());
        let worker_shared = Arc::clone(&shared);

        thread::Builder::new()
            .name("mdfile-test-blocked-read".into())
            .spawn(move || {
                let _permit = permit;
                let Some(scope) = worker_cancel.enter_scope(&*canceller) else {
                    let _ = exited_tx.send(());
                    return;
                };
                let _ = entered_tx.send(thread::current().id());
                // Simulate a stuck synchronous OS call that blocks until released.
                let _ = release_rx.recv();
                drop(scope);
                if !worker_cancel.is_cancelled() {
                    let mut st = worker_shared.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.cancelled {
                        st.events.push(ReaderEvent::Complete {
                            id,
                            result: Ok(Snapshot::fixture(vec![], &CompactView::default())),
                        });
                    }
                }
                drop(_permit);
                let _ = exited_tx.send(());
            })?;

        let worker_tid = entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("blocked worker entered cancel scope");
        self.blocked.push(BlockedWorkerControl {
            worker_tid,
            release_tx,
            exited_rx,
        });

        Ok(BlockingFakeReadHandle {
            id,
            cancel,
            permit_handle,
            shared,
            done_or_cancelled: false,
        })
    }
}

#[test]
fn blocked_read_cancel_navigate_away_drop_and_timeout_never_block_over_16ms() {
    const BUDGET: Duration = Duration::from_millis(16);

    let canceller = FakeCanceller::default();
    let net = NetServices::new(
        NetConfig::default(),
        Arc::new(UncOnlyClassifier),
        Arc::new(canceller.clone()),
    );
    let server = ServerKey::unc("stuck");
    let share1 = unc_dir("stuck", "s1", &[]);
    let share2 = unc_dir("stuck", "s2", &[]);
    let share3 = unc_dir("stuck", "s3", &[]);
    let local = local_dir(&["FastLocal"]);

    // --- 1. Live cancel() while worker is blocked ---
    let mut pane = PaneListing::with_reachability(
        BlockingFakeReader::new(net.clone()),
        StubWatcher,
        net.reachability().clone(),
    );
    pane.navigate(share1.clone(), at_secs(0));
    let worker1 = pane.reader_mut().take_latest_blocked();
    assert_eq!(net.limiter().usage(&server).active_ops, 1);
    assert_eq!(net.limiter().usage(&server).abandoned_ops, 0);

    let t = Instant::now();
    pane.cancel(at_secs(1));
    assert!(
        t.elapsed() <= BUDGET,
        "cancel() blocked for {:?}",
        t.elapsed()
    );
    assert_eq!(pane.phase(), &PanePhase::Idle);
    assert!(canceller.cancelled_threads().contains(&worker1.worker_tid));
    // Slot MUST remain held (abandoned_ops == 1) until worker actually returns!
    assert_eq!(
        net.limiter().usage(&server),
        ServerUsage {
            active_ops: 0,
            abandoned_ops: 1,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );
    worker1.release_and_wait();
    assert_eq!(net.limiter().in_flight_ops(&server), 0);

    // --- 2. Live navigate-away while worker is blocked ---
    pane.navigate(share1.clone(), at_secs(2));
    let worker2 = pane.reader_mut().take_latest_blocked();
    assert_eq!(net.limiter().usage(&server).active_ops, 1);

    let t = Instant::now();
    pane.navigate(local.clone(), at_secs(3));
    assert!(
        t.elapsed() <= BUDGET,
        "navigate-away blocked for {:?}",
        t.elapsed()
    );
    assert!(canceller.cancelled_threads().contains(&worker2.worker_tid));
    assert_eq!(
        net.limiter().usage(&server),
        ServerUsage {
            active_ops: 0,
            abandoned_ops: 1,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );
    // Local folder completes immediately even while remote worker2 is still stuck!
    let t = Instant::now();
    pane.poll(at_ms(3_010));
    assert!(t.elapsed() <= BUDGET);
    assert_eq!(pane.phase(), &PanePhase::Ready { location: local });

    worker2.release_and_wait();
    assert_eq!(net.limiter().in_flight_ops(&server), 0);

    // --- 3. Live drop(pane) while worker is blocked ---
    pane.navigate(share2.clone(), at_secs(10));
    let worker3 = pane.reader_mut().take_latest_blocked();
    assert_eq!(net.limiter().usage(&server).active_ops, 1);

    let t = Instant::now();
    drop(pane);
    assert!(
        t.elapsed() <= BUDGET,
        "drop(pane) blocked for {:?}",
        t.elapsed()
    );
    assert!(canceller.cancelled_threads().contains(&worker3.worker_tid));
    assert_eq!(
        net.limiter().usage(&server),
        ServerUsage {
            active_ops: 0,
            abandoned_ops: 1,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );
    worker3.release_and_wait();
    assert_eq!(net.limiter().in_flight_ops(&server), 0);

    // --- 4. Live 15 s deadline abandonment while worker is blocked ---
    let mut pane_to = PaneListing::with_reachability(
        BlockingFakeReader::new(net.clone()),
        StubWatcher,
        net.reachability().clone(),
    );
    pane_to.navigate(share3.clone(), at_secs(20));
    let worker4 = pane_to.reader_mut().take_latest_blocked();

    for at in [at_ms(20_150), at_secs(22), at_secs(35)] {
        let t = Instant::now();
        pane_to.poll(at);
        assert!(
            t.elapsed() <= BUDGET,
            "poll() blocked for {:?}",
            t.elapsed()
        );
        let t = Instant::now();
        pane_to.tick(at);
        assert!(
            t.elapsed() <= BUDGET,
            "tick() blocked for {:?}",
            t.elapsed()
        );
    }
    assert!(matches!(
        pane_to.phase(),
        PanePhase::Failed(err) if err.kind == ListingErrorKind::TimedOut
    ));
    assert!(canceller.cancelled_threads().contains(&worker4.worker_tid));
    assert!(
        net.reachability()
            .check_location(&share3, at_secs(36))
            .is_some(),
        "deadline abandonment must mark host unreachable for 30 s"
    );
    assert_eq!(
        net.limiter().usage(&server),
        ServerUsage {
            active_ops: 0,
            abandoned_ops: 1,
            active_watches: 0,
            abandoned_watches: 0,
        }
    );

    let t = Instant::now();
    drop(pane_to);
    assert!(t.elapsed() <= BUDGET);
    worker4.release_and_wait();
    assert_eq!(net.limiter().in_flight_ops(&server), 0);
}
