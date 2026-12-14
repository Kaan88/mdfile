use super::*;
use crate::listing::real::real_pane_listing;
use crate::listing::{
    FolderReader, FolderWatcher, ListingErrorKind, PaneListing, PanePhase, PendingWatch,
    ReadHandle, ReaderEvent, ReaderId, WatchHandle, WatchInit, WatchOptions, WatchStart,
};
use crate::location::{FolderPath, Location, PathRoot};
use mdshared_app::dirlist::{BatchOptions, Entry, Kind};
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
}

struct FakeThreadHandle {
    cancels: Arc<AtomicUsize>,
    dropped_handles: Arc<AtomicUsize>,
}

impl ThreadIoCancel for FakeThreadHandle {
    fn cancel_synchronous_io(&self) -> CancelIoOutcome {
        self.cancels.fetch_add(1, Ordering::SeqCst);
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
            cancels: Arc::clone(&self.cancels),
            dropped_handles: Arc::clone(&self.dropped_handles),
        }))
    }
}

// --- Minimal fake reader/watcher for multi-pane reachability integration ----

#[derive(Default)]
struct StubReadState {
    events: VecDeque<ReaderEvent>,
    result: Option<io::Result<Vec<Entry>>>,
    cancelled: bool,
}

#[derive(Clone)]
struct StubReadController {
    id: ReaderId,
    state: Rc<RefCell<StubReadState>>,
}

impl StubReadController {
    fn complete_ok(&self, entries: Vec<Entry>) {
        let total = entries.len();
        self.state.borrow_mut().result = Some(Ok(entries));
        self.state
            .borrow_mut()
            .events
            .push_back(ReaderEvent::Complete { id: self.id, total });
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

    fn take_checked(&mut self) -> Option<io::Result<Vec<Entry>>> {
        self.state.borrow_mut().result.take()
    }

    fn cancel(&mut self) {
        let mut s = self.state.borrow_mut();
        s.cancelled = true;
        s.events.clear();
        s.result = None;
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

    fn start_read(&mut self, _path: &FolderPath, _options: BatchOptions) -> io::Result<Self::Read> {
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
    fn take_with_snapshot(&mut self) -> (Vec<Signal>, Option<Vec<Entry>>) {
        (Vec::new(), None)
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

    // Timeout again, then success immediately clears the unreachable mark before 30 s.
    cache.record_timeout_location(&media, at_secs(50));
    assert!(cache.check_location(&docs, at_secs(55)).is_some());
    cache.record_reachable_location(&docs, at_secs(56));
    assert!(cache.check_location(&media, at_secs(56)).is_none());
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
    cache.record_timeout_location(&z_path, at_secs(10));
    assert!(cache.check(&x_path, at_secs(12)).is_some());
    assert!(cache.check(&unc_path, at_secs(12)).is_some());
    assert!(cache.check(&y_path, at_secs(12)).is_none());
    assert!(cache.check(&c_path, at_secs(12)).is_none());

    // Success on \\NAS\Docs clears Z:\ and X:\ immediately.
    cache.record_reachable_location(&unc_path, at_secs(13));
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
