//! Integration smoke test for the real `CompactRead` / `DirWatcher` adapters.
//!
//! Kept separate from `mdfile-core`'s unit tests so the unit suite remains
//! completely disk-free and wall-clock-free.

use mdfile_core::address::{NoEnv, parse_address};
use mdfile_core::listing::real::{
    HeldReads, RealFolderReader, real_pane_listing, real_pane_listing_held,
};
use mdfile_core::listing::{FolderReader, PanePhase, ReadHandle, ReaderEvent, WatchStatus};
use mdfile_core::location::{FolderPath, PathRoot};
use mdfile_core::net::{
    CancelIoOutcome, DriveClassifier, DriveRemote, MappedDriveTable, NetConfig, NetServices,
    OpKind, ServerKey, SyncIoCanceller, ThreadIoCancel,
};
use mdshared_app::dirlist::{BatchOptions, Kind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

#[test]
fn stream_paths_survive_final_sort_and_a_deferred_view_then_watch_refreshes() {
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!("mdfile-stream-view-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let fixture = TempDir(dir);
    for name in ["a.txt", "b.txt", "c.log"] {
        std::fs::write(fixture.0.join(name), b"abc").unwrap();
    }
    let location = parse_address(fixture.0.to_str().unwrap(), None, &NoEnv).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut pane = real_pane_listing(&NetServices::default(), move || {
        let _ = tx.try_send(());
    });
    pane.set_batch_options(
        BatchOptions::new()
            .with_max_entries(1)
            .with_max_pending_batches(1),
    );
    pane.navigate(location, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(5);
    let wait = |pane: &mdfile_core::listing::real::RealPaneListing| {
        let now = Instant::now();
        assert!(now < deadline, "stalled: {:?}", pane.phase());
        let at = pane.next_deadline().unwrap_or(deadline).min(deadline);
        let _ = rx.recv_timeout(at.saturating_duration_since(now));
    };
    wait(&pane);
    pane.poll(Instant::now());
    assert!(pane.is_provisional());
    let first = pane.path_at(0).unwrap();
    pane.set_filter(".txt", Instant::now());
    assert!(pane.view_pending());
    let mut row = None;
    while pane.phase().is_loading() || pane.view_pending() || !pane.is_watching() {
        wait(&pane);
        let update = pane.poll(Instant::now());
        if let Some(map) = update.provisional_remap {
            row = map.get(0);
            assert_eq!(pane.path_at(row.unwrap()).unwrap(), first);
        } else {
            for map in update.remaps {
                row = row.and_then(map.mapping());
            }
        }
    }
    assert_eq!(row, pane.listing().unwrap().row_of(&first));
    assert_eq!(pane.row_count(), 2);
    assert_eq!(pane.total_entries(), 3);
    std::fs::write(fixture.0.join("0.txt"), b"new").unwrap();
    while pane.row_count() == 2 {
        wait(&pane);
        let update = pane.poll(Instant::now());
        assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
        if pane.row_count() == 3 {
            assert_eq!(update.remaps[0].get(0), Some(1));
        }
    }
    assert_eq!(pane.path_at(0), Some(fixture.0.join("0.txt")));
}

#[test]
fn real_adapter_smoke_lists_temp_dir_and_registers_watch_async() {
    let unique = format!(
        "mdfile-listing-smoke-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let temp_dir: PathBuf = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    std::fs::write(temp_dir.join("beta.txt"), b"hello").expect("write beta");
    std::fs::write(temp_dir.join("alpha.txt"), b"world").expect("write alpha");

    let location =
        parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");

    let net = NetServices::default();
    let woken = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&woken);
    let mut pane = real_pane_listing(&net, move || w.store(true, Ordering::Release));
    pane.navigate(location.clone(), Instant::now());

    // Poll until the background CompactRead completes AND the async watcher registers.
    let deadline = Instant::now() + Duration::from_secs(5);
    while (pane.active_read_id().is_some()
        || matches!(pane.watch_status(), WatchStatus::Pending { .. }))
        && Instant::now() < deadline
    {
        pane.poll(Instant::now());
        if pane.active_read_id().is_some()
            || matches!(pane.watch_status(), WatchStatus::Pending { .. })
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    let names: Vec<String> = pane
        .visible_entries()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    let phase = pane.phase().clone();
    let watch_status = pane.watch_status().clone();
    drop(pane);
    let _ = std::fs::remove_dir_all(&temp_dir);

    assert_eq!(phase, PanePhase::Ready { location });
    assert_eq!(names, vec!["alpha.txt", "beta.txt"]);
    assert_eq!(watch_status, WatchStatus::Active);
}

#[test]
fn remote_classified_drive_streams_via_net_worker_and_releases_permits() {
    let unique = format!(
        "mdfile-remote-worker-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let temp_dir: PathBuf = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(temp_dir.join("sub_dir")).expect("create sub_dir");
    std::fs::write(temp_dir.join("zeta.txt"), b"12345").expect("write zeta");
    std::fs::write(temp_dir.join("alpha.txt"), b"abc").expect("write alpha");

    let location =
        parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");

    let drives = MappedDriveTable::new();
    let expected_server = match location.as_folder().map(|f| f.root()) {
        Some(PathRoot::Drive(letter)) => {
            drives.set_mapped_unc(*letter, "Test-NAS");
            Some(ServerKey::unc("test-nas"))
        }
        _ => None,
    };

    let net = NetServices::with_classifier(Arc::new(drives));
    let mut pane = real_pane_listing(&net, || {});
    pane.navigate(location.clone(), Instant::now());

    let deadline = Instant::now() + Duration::from_secs(5);
    while (pane.active_read_id().is_some()
        || matches!(pane.watch_status(), WatchStatus::Pending { .. }))
        && Instant::now() < deadline
    {
        pane.poll(Instant::now());
        if pane.active_read_id().is_some()
            || matches!(pane.watch_status(), WatchStatus::Pending { .. })
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    if expected_server.is_some() {
        let now = Instant::now();
        let held: Vec<_> = (0..net.config().max_ops_per_server)
            .map(|_| net.acquire(&location, OpKind::FolderRead, now).unwrap())
            .collect();
        pane.recover_remote(now);
        assert_eq!(pane.row_count(), 3);
        assert!(pane.is_watching());
        assert!(pane.active_read_id().is_none());
        assert!(net.reachability().check_location(&location, now).is_none());
        let retry = pane.next_deadline().expect("busy admission retry");
        drop(held);
        pane.tick(retry);
        assert!(pane.active_read_id().is_some());
        while pane.active_read_id().is_some() && Instant::now() < deadline {
            pane.poll(Instant::now().max(retry));
            std::thread::yield_now();
        }
        assert!(pane.active_read_id().is_none());
        assert!(pane.refresh_error().is_none());
    }

    let entries: Vec<(String, Kind, u64)> = pane
        .visible_entries()
        .map(|entry| {
            (
                entry.name.to_string_lossy().into_owned(),
                entry.kind,
                entry.size,
            )
        })
        .collect();
    let phase = pane.phase().clone();
    let watch_status = pane.watch_status().clone();
    drop(pane);
    let _ = std::fs::remove_dir_all(&temp_dir);

    assert_eq!(phase, PanePhase::Ready { location });
    assert_eq!(watch_status, WatchStatus::Active);
    assert_eq!(
        entries,
        vec![
            ("sub_dir".to_string(), Kind::Folder, 0),
            ("alpha.txt".to_string(), Kind::File, 3),
            ("zeta.txt".to_string(), Kind::File, 5),
        ]
    );
    if let Some(server) = expected_server {
        assert_eq!(net.limiter().in_flight_ops(&server), 0);
        assert_eq!(net.limiter().in_flight_watches(&server), 0);
    }
}

/// Holds a worker that is about to give its permit back: its cancel handle is
/// dropped then, outside the signal's lock, so cancelling never waits for it.
struct Gate {
    held: std::sync::mpsc::Sender<()>,
    open: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

struct GateHandle {
    held: std::sync::mpsc::Sender<()>,
    open: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl SyncIoCanceller for Gate {
    fn capture_current_thread(&self) -> Option<Box<dyn ThreadIoCancel>> {
        Some(Box::new(GateHandle {
            held: self.held.clone(),
            open: Arc::clone(&self.open),
        }))
    }
}

impl ThreadIoCancel for GateHandle {
    fn cancel_synchronous_io(&self) -> CancelIoOutcome {
        CancelIoOutcome::NotPending
    }
}

impl Drop for GateHandle {
    fn drop(&mut self) {
        let _ = self.held.send(());
        let _ = self.open.lock().unwrap().recv();
    }
}

/// Every folder is on one share, so no real server is asked.
struct OneShare;

impl DriveClassifier for OneShare {
    fn classify_drive(&self, _: char) -> DriveRemote {
        DriveRemote::MappedUnc {
            server: "test-nas".into(),
        }
    }

    fn server_key_for_folder(&self, _: &FolderPath) -> Option<ServerKey> {
        Some(ServerKey::unc("test-nas"))
    }
}

#[test]
fn a_cancelled_share_read_counts_for_its_owner_until_the_worker_ends() {
    const SOON: Duration = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("mdfile-held-read-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (open, gate) = std::sync::mpsc::channel();
    let (held, holds) = std::sync::mpsc::channel();
    let (woken, wakes) = std::sync::mpsc::channel();
    let gate = Gate {
        held,
        open: Arc::new(Mutex::new(gate)),
    };
    let net = NetServices::new(NetConfig::default(), Arc::new(OneShare), Arc::new(gate));
    let server = ServerKey::unc("test-nas");
    let share = parse_address(dir.to_str().unwrap(), None, &NoEnv).unwrap();
    let (tree, other) = (HeldReads::default(), HeldReads::default());
    let mut pane = real_pane_listing_held(&net, tree.clone(), move || {
        let _ = woken.send(());
    });
    pane.navigate(share, Instant::now());
    let read = pane.active_read_id().unwrap();
    holds.recv_timeout(SOON).expect("the worker is at the gate");
    assert_eq!(tree.reads(&server), [read]);
    assert_eq!(net.limiter().abandoned_ops(&server), 0);
    drop(pane);
    // Cancelled, but the worker is still there.
    assert_eq!(tree.reads(&server), [read]);
    assert_eq!(net.limiter().abandoned_ops(&server), 1);
    assert_eq!(tree.reads(&ServerKey::unc("else")), []);
    assert_eq!(other.reads(&server), []);
    // The next wake is the one that says the permit is free.
    while wakes.try_recv().is_ok() {}
    open.send(()).unwrap();
    wakes.recv_timeout(SOON).unwrap();
    assert_eq!(tree.reads(&server), []);
    assert_eq!(net.limiter().in_flight_ops(&server), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Clone, Default)]
struct RecordingCanceller {
    captured_threads: Arc<Mutex<Vec<ThreadId>>>,
    cancelled_threads: Arc<Mutex<Vec<ThreadId>>>,
    dropped_threads: Arc<Mutex<Vec<ThreadId>>>,
    cancels: Arc<AtomicUsize>,
}

struct RecordingHandle {
    owner_tid: ThreadId,
    cancelled_threads: Arc<Mutex<Vec<ThreadId>>>,
    dropped_threads: Arc<Mutex<Vec<ThreadId>>>,
    cancels: Arc<AtomicUsize>,
}

impl ThreadIoCancel for RecordingHandle {
    fn cancel_synchronous_io(&self) -> CancelIoOutcome {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        self.cancelled_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.owner_tid);
        CancelIoOutcome::Cancelled
    }
}

impl Drop for RecordingHandle {
    fn drop(&mut self) {
        self.dropped_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(thread::current().id());
    }
}

impl SyncIoCanceller for RecordingCanceller {
    fn capture_current_thread(&self) -> Option<Box<dyn ThreadIoCancel>> {
        let tid = thread::current().id();
        self.captured_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tid);
        Some(Box::new(RecordingHandle {
            owner_tid: tid,
            cancelled_threads: Arc::clone(&self.cancelled_threads),
            dropped_threads: Arc::clone(&self.dropped_threads),
            cancels: Arc::clone(&self.cancels),
        }))
    }
}

#[test]
fn remote_read_respects_batch_options_and_backpressure_and_holds_permit_until_worker_exits() {
    let unique = format!(
        "mdfile-remote-backpressure-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let temp_dir: PathBuf = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    const FILE_COUNT: usize = 20;
    for i in 0..FILE_COUNT {
        std::fs::write(temp_dir.join(format!("item_{i:02}.txt")), b"x").expect("write file");
    }

    let location =
        parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");
    let folder = location.as_folder().expect("folder").clone();

    let PathRoot::Drive(letter) = *folder.root() else {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return;
    };

    let drives = MappedDriveTable::new();
    drives.set_mapped_unc(letter, "backpressure-nas");
    let server = ServerKey::unc("backpressure-nas");
    let canceller = RecordingCanceller::default();
    let net = NetServices::new(
        NetConfig::default(),
        Arc::new(drives),
        Arc::new(canceller.clone()),
    );

    let woken = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&woken);
    let mut reader = RealFolderReader::with_net(net.clone(), move || {
        w.store(true, Ordering::Release);
    });

    // Strict BatchOptions: at most 2 entries per batch and at most 1 undrained batch in flight.
    let options = BatchOptions::new()
        .with_max_entries(2)
        .with_max_wait(None)
        .with_max_pending_batches(1);

    let caller_tid = thread::current().id();
    let mut handle = reader
        .start_read(&folder, options, Default::default())
        .expect("remote read admitted");

    // Wait until the worker has queued its first batch and paused on backpressure.
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !woken.load(Ordering::Acquire) && Instant::now() < wait_deadline {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        woken.load(Ordering::Acquire),
        "worker should wake on batch 1"
    );

    // Give the worker a brief moment to hit the max_pending_batches=1 backpressure wait.
    thread::sleep(Duration::from_millis(20));

    // While paused on backpressure: permit MUST still be held and cancel guard MUST be live
    // on the worker thread (not the caller thread).
    assert_eq!(net.limiter().in_flight_ops(&server), 1);
    let captured = canceller
        .captured_threads
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(captured.len(), 1);
    let worker_tid = captured[0];
    assert_ne!(worker_tid, caller_tid);
    assert!(
        canceller
            .dropped_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "worker guard must stay alive while worker is paused on backpressure"
    );

    // First drain must respect max_pending_batches=1 and max_entries=2 (not all 20 entries!).
    let first_events = handle.take_events();
    let mut batches = 0usize;
    let mut streamed_entries = 0usize;
    let mut complete_total = None;
    assert_eq!(
        first_events.len(),
        1,
        "backpressure (max_pending_batches=1) must hold queue to 1 batch before drain"
    );
    for event in first_events {
        match event {
            ReaderEvent::Batch { entries, .. } => {
                assert!(!entries.is_empty() && entries.len() <= 2);
                batches += 1;
                streamed_entries += entries.len();
            }
            ReaderEvent::Complete { result, .. } => complete_total = Some(result.unwrap().total()),
            ReaderEvent::Error { error, .. } => panic!("unexpected entry error: {error}"),
        }
    }
    assert!(complete_total.is_none());

    // Drain remaining batches until Complete arrives.
    let done_deadline = Instant::now() + Duration::from_secs(5);
    while complete_total.is_none() && Instant::now() < done_deadline {
        let events = handle.take_events();
        if events.is_empty() {
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        for event in events {
            match event {
                ReaderEvent::Batch { entries, .. } => {
                    assert!(
                        !entries.is_empty() && entries.len() <= 2,
                        "batch size {} exceeded BatchOptions::max_entries(2)",
                        entries.len()
                    );
                    batches += 1;
                    streamed_entries += entries.len();
                }
                ReaderEvent::Complete { result, .. } => {
                    complete_total = Some(result.unwrap().total());
                }
                ReaderEvent::Error { error, .. } => panic!("unexpected entry error: {error}"),
            }
        }
    }

    assert_eq!(complete_total, Some(FILE_COUNT));
    assert_eq!(streamed_entries, FILE_COUNT);
    assert_eq!(batches, FILE_COUNT / 2);

    // Toolkit guarantees the worker guard dropped BEFORE Complete was published.
    assert_eq!(net.limiter().in_flight_ops(&server), 0);
    let dropped = canceller
        .dropped_threads
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(dropped, vec![worker_tid]);

    drop(handle);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn remote_read_cancel_during_backpressure_triggers_cancel_io_and_releases_permit_on_exit() {
    let unique = format!(
        "mdfile-remote-cancel-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let temp_dir: PathBuf = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    for i in 0..20 {
        std::fs::write(temp_dir.join(format!("file_{i:02}.txt")), b"y").expect("write file");
    }

    let location =
        parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");
    let folder = location.as_folder().expect("folder").clone();

    let PathRoot::Drive(letter) = *folder.root() else {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return;
    };

    let drives = MappedDriveTable::new();
    drives.set_mapped_unc(letter, "cancel-nas");
    let server = ServerKey::unc("cancel-nas");
    let canceller = RecordingCanceller::default();
    let net = NetServices::new(
        NetConfig::default(),
        Arc::new(drives),
        Arc::new(canceller.clone()),
    );

    let woken = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&woken);
    let mut reader = RealFolderReader::with_net(net.clone(), move || {
        w.store(true, Ordering::Release);
    });

    let options = BatchOptions::new()
        .with_max_entries(1)
        .with_max_wait(None)
        .with_max_pending_batches(1);

    let mut handle = reader
        .start_read(&folder, options, Default::default())
        .expect("remote read admitted");

    // Wait until worker is paused on backpressure holding permit + cancel guard.
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !woken.load(Ordering::Acquire) && Instant::now() < wait_deadline {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(woken.load(Ordering::Acquire));
    thread::sleep(Duration::from_millis(20));

    assert_eq!(net.limiter().in_flight_ops(&server), 1);
    assert_eq!(net.limiter().abandoned_ops(&server), 0);
    let worker_tid = canceller
        .captured_threads
        .lock()
        .unwrap_or_else(|e| e.into_inner())[0];

    // Cancel while paused on backpressure: triggers CancelSynchronousIo on worker_tid and
    // unblocks the worker so it drops its guard and releases the server permit on exit.
    handle.cancel();
    // `CompactRead::cancel()` wakes the paused worker before `CancelSynchronousIo` is
    // requested, so the worker may already have left its cancel scope: zero or one cancel
    // calls are both correct here, but any call must target the worker's thread. The
    // blocked-worker tests are the ones that require the cancel call.
    let cancels = canceller.cancels.load(Ordering::SeqCst);
    assert!(cancels <= 1, "at most one cancel call, got {cancels}");
    let cancelled = canceller
        .cancelled_threads
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert!(cancelled.iter().all(|tid| *tid == worker_tid));
    assert_eq!(cancelled.len(), cancels);

    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while net.limiter().in_flight_ops(&server) > 0 && Instant::now() < exit_deadline {
        thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(net.limiter().in_flight_ops(&server), 0);
    assert_eq!(net.limiter().abandoned_ops(&server), 0);
    assert_eq!(
        *canceller
            .dropped_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
        vec![worker_tid]
    );
    assert!(handle.take_events().is_empty());

    drop(handle);
    let _ = std::fs::remove_dir_all(&temp_dir);
}
