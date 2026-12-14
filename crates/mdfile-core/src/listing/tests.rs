use super::real::{RealFolderReader, RealFolderWatcher};
use super::*;
use crate::location::{FolderPath, PathRoot};
use mdshared_app::dirlist::Kind;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// --- Helpers ----------------------------------------------------------------

fn local_folder(segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::Drive('C'),
        segments.iter().map(|s| (*s).to_string()).collect(),
    ))
}

fn unc_folder(server: &str, share: &str, segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::unc(server, share),
        segments.iter().map(|s| (*s).to_string()).collect(),
    ))
}

fn make_entry(folder: &Location, name: &str, kind: Kind) -> Entry {
    let dir = folder.as_folder().expect("folder").to_path_buf();
    Entry {
        path: dir.join(name),
        name: name.to_string(),
        kind,
        size: 128,
        modified: None,
        created: None,
        hidden: false,
    }
}

fn visible_names<R, W, C>(pane: &PaneListing<R, W, C>) -> Vec<String>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    pane.listing()
        .visible()
        .map(|entry| entry.name.clone())
        .collect()
}

// --- Fake Reader ------------------------------------------------------------

#[derive(Default)]
struct FakeReadState {
    events: VecDeque<ReaderEvent>,
    result: Option<io::Result<Vec<Entry>>>,
    cancelled: bool,
}

#[derive(Clone)]
struct FakeReadController {
    id: ReaderId,
    state: Rc<RefCell<FakeReadState>>,
}

impl FakeReadController {
    fn push_event(&self, event: ReaderEvent) {
        self.state.borrow_mut().events.push_back(event);
    }

    fn push_batch(&self, entries: Vec<Entry>) {
        self.push_event(ReaderEvent::Batch {
            id: self.id,
            entries,
        });
    }

    fn push_error(&self, error: io::Error) {
        self.push_event(ReaderEvent::Error { id: self.id, error });
    }

    fn complete_ok(&self, entries: Vec<Entry>) {
        let total = entries.len();
        self.state.borrow_mut().result = Some(Ok(entries));
        self.push_event(ReaderEvent::Complete { id: self.id, total });
    }

    fn complete_err(&self, error: io::Error) {
        let kind = error.kind();
        let msg = error.to_string();
        self.push_event(ReaderEvent::Error {
            id: self.id,
            error: io::Error::new(kind, msg.clone()),
        });
        self.state.borrow_mut().result = Some(Err(io::Error::new(kind, msg)));
        self.push_event(ReaderEvent::Complete {
            id: self.id,
            total: 0,
        });
    }

    fn is_cancelled(&self) -> bool {
        self.state.borrow().cancelled
    }
}

struct FakeReadHandle {
    id: ReaderId,
    state: Rc<RefCell<FakeReadState>>,
}

impl ReadHandle for FakeReadHandle {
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

struct FakeReader {
    next_id: u64,
    started: Vec<(FolderPath, FakeReadController)>,
    fail_next_start: Option<io::Error>,
}

impl FakeReader {
    fn new() -> Self {
        Self {
            next_id: 1,
            started: Vec::new(),
            fail_next_start: None,
        }
    }

    fn latest(&self) -> FakeReadController {
        self.started.last().expect("read started").1.clone()
    }

    fn start_count(&self) -> usize {
        self.started.len()
    }
}

impl FolderReader for FakeReader {
    type Read = FakeReadHandle;

    fn start_read(&mut self, path: &FolderPath, _options: BatchOptions) -> io::Result<Self::Read> {
        if let Some(err) = self.fail_next_start.take() {
            return Err(err);
        }
        let id = ReaderId::new(self.next_id);
        self.next_id += 1;
        let state = Rc::new(RefCell::new(FakeReadState::default()));
        let controller = FakeReadController {
            id,
            state: Rc::clone(&state),
        };
        self.started.push((path.clone(), controller));
        Ok(FakeReadHandle { id, state })
    }
}

// --- Fake Watcher -----------------------------------------------------------

#[derive(Default)]
struct FakeWatchState {
    signals: Vec<Signal>,
    snapshot: Option<Vec<Entry>>,
    dropped: bool,
}

#[derive(Clone)]
struct FakeWatchController {
    options: WatchOptions,
    state: Rc<RefCell<FakeWatchState>>,
}

impl FakeWatchController {
    fn push_signal(&self, signal: Signal) {
        self.state.borrow_mut().signals.push(signal);
    }

    fn push_rescan_with_snapshot(&self, entries: Vec<Entry>) {
        let mut s = self.state.borrow_mut();
        s.signals.push(Signal::Rescan);
        s.snapshot = Some(entries);
    }

    fn is_dropped(&self) -> bool {
        self.state.borrow().dropped
    }
}

struct FakeWatchHandle {
    state: Rc<RefCell<FakeWatchState>>,
}

impl WatchHandle for FakeWatchHandle {
    fn take_with_snapshot(&mut self) -> (Vec<Signal>, Option<Vec<Entry>>) {
        let mut s = self.state.borrow_mut();
        (std::mem::take(&mut s.signals), s.snapshot.take())
    }
}

impl Drop for FakeWatchHandle {
    fn drop(&mut self) {
        self.state.borrow_mut().dropped = true;
    }
}

struct FakeWatcher {
    started: Vec<(FolderPath, FakeWatchController)>,
}

impl FakeWatcher {
    fn new() -> Self {
        Self {
            started: Vec::new(),
        }
    }

    fn latest(&self) -> FakeWatchController {
        self.started.last().expect("watch started").1.clone()
    }
}

impl FolderWatcher for FakeWatcher {
    type Watch = FakeWatchHandle;

    fn start_watch(&mut self, path: &FolderPath, options: WatchOptions) -> io::Result<Self::Watch> {
        let state = Rc::new(RefCell::new(FakeWatchState::default()));
        let controller = FakeWatchController {
            options,
            state: Rc::clone(&state),
        };
        self.started.push((path.clone(), controller));
        Ok(FakeWatchHandle { state })
    }
}

// --- Fake Reachability ------------------------------------------------------

#[derive(Default)]
struct FakeReachability {
    blocked_until: Option<(Location, Instant, String)>,
    reachable_calls: usize,
    timeout_calls: usize,
}

impl Reachability for FakeReachability {
    fn check(&self, location: &Location, now: Instant) -> Option<String> {
        if let Some((blocked, until, reason)) = &self.blocked_until
            && blocked == location
            && now < *until
        {
            return Some(reason.clone());
        }
        None
    }

    fn record_reachable(&mut self, _location: &Location, _now: Instant) {
        self.reachable_calls += 1;
    }

    fn record_timeout(&mut self, location: &Location, now: Instant) {
        self.timeout_calls += 1;
        self.blocked_until = Some((
            location.clone(),
            now + Duration::from_secs(30),
            "Host timed out recently.".to_string(),
        ));
    }
}

// --- State machine tests ----------------------------------------------------

#[test]
fn load_stages_advance_at_exact_plan_timings() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let nas = unc_folder("nas", "media", &[]);
    let t0 = Instant::now();

    let u = pane.navigate(nas.clone(), t0);
    assert!(u.changed);
    assert_eq!(u.next_deadline, Some(t0 + PROGRESS_LINE_AFTER));
    assert_eq!(
        pane.phase(),
        &PanePhase::Loading {
            target: nas.clone(),
            stage: LoadStage::Quiet,
            started_at: t0,
        }
    );
    assert!(!pane.phase().shows_progress_line());
    assert_eq!(pane.phase().connecting_label(), None);

    // Just before 150 ms: still Quiet.
    let u = pane.tick(t0 + Duration::from_millis(149));
    assert!(!u.changed);
    assert_eq!(u.next_deadline, Some(t0 + PROGRESS_LINE_AFTER));

    // At 150 ms: ProgressLine.
    let u = pane.tick(t0 + Duration::from_millis(150));
    assert!(u.changed);
    assert_eq!(u.next_deadline, Some(t0 + CONNECTING_AFTER));
    assert_eq!(
        pane.phase(),
        &PanePhase::Loading {
            target: nas.clone(),
            stage: LoadStage::ProgressLine,
            started_at: t0,
        }
    );
    assert!(pane.phase().shows_progress_line());

    // Just before 2 s: still ProgressLine.
    let u = pane.tick(t0 + Duration::from_millis(1_999));
    assert!(!u.changed);

    // At 2 s: Connecting.
    let u = pane.tick(t0 + Duration::from_secs(2));
    assert!(u.changed);
    assert_eq!(u.next_deadline, Some(t0 + TIMEOUT_AFTER));
    assert_eq!(
        pane.phase().connecting_label().as_deref(),
        Some("Connecting to \\\\nas\\media…")
    );

    // Just before 15 s: still Connecting.
    let u = pane.tick(t0 + Duration::from_millis(14_999));
    assert!(!u.changed);

    // At 15 s: Failed(TimedOut), read abandoned/cancelled.
    let read = pane.reader().latest();
    let u = pane.tick(t0 + Duration::from_secs(15));
    assert!(u.changed);
    assert_eq!(u.next_deadline, None);
    assert!(read.is_cancelled());
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::TimedOut);
            assert_eq!(err.location, nas);
            assert!(err.offer_network_settings);
            assert!(!err.offer_open_in_explorer);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn keeps_previous_content_until_first_batch_then_streams_and_completes() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let alpha = local_folder(&["Alpha"]);
    let beta = local_folder(&["Beta"]);
    let t0 = Instant::now();

    // Load Alpha to Ready.
    pane.navigate(alpha.clone(), t0);
    pane.reader().latest().complete_ok(vec![
        make_entry(&alpha, "b.txt", Kind::File),
        make_entry(&alpha, "a.txt", Kind::File),
    ]);
    pane.poll(t0 + Duration::from_millis(5));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: alpha.clone()
        }
    );
    assert_eq!(pane.content_location(), Some(&alpha));
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt"]);

    // Navigate to Beta: previous content stays visible during Quiet and ProgressLine.
    let t1 = t0 + Duration::from_millis(20);
    pane.navigate(beta.clone(), t1);
    pane.poll(t1 + Duration::from_millis(50));
    assert_eq!(pane.target_location(), Some(&beta));
    assert_eq!(pane.content_location(), Some(&alpha));
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt"]);

    pane.poll(t1 + Duration::from_millis(200));
    assert!(pane.phase().shows_progress_line());
    assert_eq!(pane.content_location(), Some(&alpha));
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt"]);

    // First usable batch arrives: immediately replaces previous content with Beta's rows.
    let beta_read = pane.reader().latest();
    beta_read.push_batch(vec![make_entry(&beta, "z.txt", Kind::File)]);
    let u = pane.poll(t1 + Duration::from_millis(210));
    assert!(u.changed);
    assert_eq!(pane.content_location(), Some(&beta));
    assert_eq!(visible_names(&pane), vec!["z.txt"]);
    assert_eq!(
        pane.phase(),
        &PanePhase::Streaming {
            target: beta.clone(),
            started_at: t1,
            batches_received: 1,
            entries_streamed: 1,
        }
    );

    // Second batch arrives: rows stay sorted and usable before Complete.
    beta_read.push_batch(vec![make_entry(&beta, "a.txt", Kind::File)]);
    pane.poll(t1 + Duration::from_millis(240));
    assert_eq!(visible_names(&pane), vec!["a.txt", "z.txt"]);

    // Complete arrives: full sorted listing replaces streamed rows and starts watching.
    beta_read.complete_ok(vec![
        make_entry(&beta, "z.txt", Kind::File),
        make_entry(&beta, "m.txt", Kind::File),
        make_entry(&beta, "a.txt", Kind::File),
    ]);
    let u = pane.poll(t1 + Duration::from_millis(260));
    assert!(u.changed);
    assert_eq!(u.next_deadline, None);
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: beta.clone()
        }
    );
    assert_eq!(visible_names(&pane), vec!["a.txt", "m.txt", "z.txt"]);
    assert!(pane.is_watching());
}

#[test]
fn empty_folder_completes_without_batches_and_clears_previous_content() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let alpha = local_folder(&["Alpha"]);
    let empty = local_folder(&["Empty"]);
    let t0 = Instant::now();

    pane.navigate(alpha.clone(), t0);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&alpha, "only.txt", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(5));
    assert_eq!(visible_names(&pane), vec!["only.txt"]);

    pane.navigate(empty.clone(), t0 + Duration::from_millis(10));
    pane.reader().latest().complete_ok(Vec::new());
    pane.poll(t0 + Duration::from_millis(12));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: empty.clone()
        }
    );
    assert_eq!(pane.content_location(), Some(&empty));
    assert!(pane.listing().is_empty());
}

#[test]
fn generations_map_read_id_and_drop_stale_read_and_watch_events() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let slow = local_folder(&["Slow"]);
    let fast = local_folder(&["Fast"]);
    let t0 = Instant::now();

    pane.navigate(slow.clone(), t0);
    let gen1 = pane.generation();
    let read1 = pane.reader().latest();
    assert_eq!(gen1.get(), 1);
    assert_eq!(pane.generation_for_read(read1.id), Some(gen1));

    // Navigate away before gen1 completes.
    pane.navigate(fast.clone(), t0 + Duration::from_millis(20));
    let gen2 = pane.generation();
    let read2 = pane.reader().latest();
    assert_eq!(gen2.get(), 2);
    assert!(read1.is_cancelled());
    assert_eq!(pane.generation_for_read(read1.id), None);
    assert_eq!(pane.generation_for_read(read2.id), Some(gen2));

    // Inject stale events carrying read1's ID into the active queue: all must be dropped.
    read2.push_event(ReaderEvent::Batch {
        id: read1.id,
        entries: vec![make_entry(&slow, "stale.txt", Kind::File)],
    });
    read2.push_event(ReaderEvent::Error {
        id: read1.id,
        error: io::Error::new(io::ErrorKind::PermissionDenied, "stale error"),
    });
    read2.push_event(ReaderEvent::Complete {
        id: read1.id,
        total: 1,
    });
    let u = pane.poll(t0 + Duration::from_millis(30));
    assert!(!u.changed);
    assert_eq!(pane.dropped_stale_events(), 3);
    assert!(pane.listing().is_empty());

    // Complete gen2 normally.
    read2.complete_ok(vec![make_entry(&fast, "fresh.txt", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(40));
    assert_eq!(visible_names(&pane), vec!["fresh.txt"]);

    // Stale watcher report tagged with gen1 is dropped.
    let stale_watch = pane.handle_watch_report(
        gen1,
        vec![Signal::Changed(Change::Created(make_entry(
            &fast,
            "ghost.txt",
            Kind::File,
        )))],
        None,
        t0 + Duration::from_millis(50),
    );
    assert!(!stale_watch.changed);
    assert_eq!(pane.dropped_stale_events(), 4);
    assert_eq!(visible_names(&pane), vec!["fresh.txt"]);
}

#[test]
fn single_entry_error_continues_while_folder_open_error_fails() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Mixed"]);
    let denied = local_folder(&["System Volume Information"]);
    let t0 = Instant::now();

    // Single unreadable entry emits Error, then Batch + Complete(Ok) succeeds.
    pane.navigate(dir.clone(), t0);
    let r1 = pane.reader().latest();
    r1.push_error(io::Error::new(io::ErrorKind::PermissionDenied, "one entry"));
    r1.push_batch(vec![make_entry(&dir, "good.txt", Kind::File)]);
    r1.complete_ok(vec![make_entry(&dir, "good.txt", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(10));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: dir });
    assert_eq!(visible_names(&pane), vec!["good.txt"]);

    // Folder-open PermissionDenied fails with "Open in Explorer" hint.
    pane.navigate(denied.clone(), t0 + Duration::from_millis(20));
    pane.reader().latest().complete_err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Access is denied.",
    ));
    pane.poll(t0 + Duration::from_millis(25));
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::PermissionDenied);
            assert!(err.offer_open_in_explorer);
            assert!(!err.offer_network_settings);
            assert_eq!(err.system_message.as_deref(), Some("Access is denied."));
        }
        other => panic!("expected Failed, got {other:?}"),
    }

    // Immediate start_read failure also transitions to Failed.
    pane.reader_mut().fail_next_start = Some(io::Error::new(
        io::ErrorKind::NotFound,
        "The system cannot find the path specified.",
    ));
    pane.navigate(local_folder(&["Missing"]), t0 + Duration::from_millis(30));
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::NotFound);
            assert!(err.system_message.is_some());
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn cancel_during_connecting_restores_previous_folder_or_returns_idle() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let local = local_folder(&["Docs"]);
    let slow = unc_folder("nas", "slow", &[]);
    let t0 = Instant::now();

    // Cancel from Idle -> Idle.
    pane.navigate(slow.clone(), t0);
    let r0 = pane.reader().latest();
    pane.tick(t0 + Duration::from_secs(2));
    assert!(pane.phase().connecting_label().is_some());
    let u = pane.cancel();
    assert!(u.changed);
    assert!(r0.is_cancelled());
    assert_eq!(pane.phase(), &PanePhase::Idle);

    // Load local folder, then navigate to slow share and cancel at Connecting -> restores local.
    pane.navigate(local.clone(), t0 + Duration::from_secs(3));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&local, "notes.md", Kind::File)]);
    pane.poll(t0 + Duration::from_secs(3) + Duration::from_millis(5));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: local.clone()
        }
    );

    pane.navigate(slow, t0 + Duration::from_secs(4));
    let r2 = pane.reader().latest();
    pane.tick(t0 + Duration::from_secs(6));
    assert!(pane.phase().connecting_label().is_some());

    let u = pane.cancel();
    assert!(u.changed);
    assert!(r2.is_cancelled());
    assert_eq!(pane.phase(), &PanePhase::Ready { location: local });
    assert_eq!(visible_names(&pane), vec!["notes.md"]);
    assert!(pane.is_watching());
}

#[test]
fn local_watcher_applies_changes_rescan_snapshot_and_reloads_on_loss() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Work"]);
    let t0 = Instant::now();

    pane.navigate(dir.clone(), t0);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "a.txt", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(5));

    let watch = pane.watcher().latest();
    assert!(watch.options.periodic_reconcile);
    assert!(watch.options.initial_entries.is_some());

    // Incremental change updates listing in place.
    watch.push_signal(Signal::Changed(Change::Created(make_entry(
        &dir,
        "b.txt",
        Kind::File,
    ))));
    let u = pane.poll(t0 + Duration::from_millis(20));
    assert!(u.changed);
    assert_eq!(u.remaps.len(), 1);
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt"]);

    // Rescan with snapshot installs entries without starting a new read.
    let gen_before = pane.generation();
    watch.push_rescan_with_snapshot(vec![make_entry(&dir, "c.txt", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(40));
    assert_eq!(pane.generation(), gen_before);
    assert_eq!(visible_names(&pane), vec!["c.txt"]);

    // Rescan without snapshot starts a new generation read.
    watch.push_signal(Signal::Rescan);
    pane.poll(t0 + Duration::from_millis(60));
    assert_eq!(pane.generation().get(), gen_before.get() + 1);
    assert!(watch.is_dropped());
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "d.txt", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(70));
    assert_eq!(visible_names(&pane), vec!["d.txt"]);

    // Local watcher Lost triggers a reload; if folder was deleted, transitions to Failed.
    let watch2 = pane.watcher().latest();
    watch2.push_signal(Signal::Lost);
    pane.poll(t0 + Duration::from_millis(90));
    assert!(pane.phase().is_loading());
    pane.reader()
        .latest()
        .complete_err(io::Error::new(io::ErrorKind::NotFound, "folder removed"));
    pane.poll(t0 + Duration::from_millis(95));
    assert!(matches!(
        pane.phase(),
        PanePhase::Failed(ListingError {
            kind: ListingErrorKind::NotFound,
            ..
        })
    ));
}

#[test]
fn network_watcher_disables_periodic_reconcile_and_disconnects_on_loss() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let share = unc_folder("nas", "media", &["photos"]);
    let t0 = Instant::now();

    pane.navigate(share.clone(), t0);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&share, "img1.jpg", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(20));

    let watch = pane.watcher().latest();
    assert!(!watch.options.periodic_reconcile);
    assert!(watch.options.initial_entries.is_none());

    // Network share drops: keeps last listing, dimmed & dated in Disconnected.
    let drop_time = t0 + Duration::from_secs(5);
    watch.push_signal(Signal::Lost);
    let u = pane.poll(drop_time);
    assert!(u.changed);
    assert!(!pane.is_watching());
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: share.clone(),
            since: drop_time,
        }
    );
    assert_eq!(visible_names(&pane), vec!["img1.jpg"]);

    // Retry reconnects and returns to Ready.
    let retry_time = drop_time + Duration::from_secs(2);
    pane.retry(retry_time);
    pane.reader().latest().complete_ok(vec![
        make_entry(&share, "img1.jpg", Kind::File),
        make_entry(&share, "img2.jpg", Kind::File),
    ]);
    pane.poll(retry_time + Duration::from_millis(30));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: share });
    assert_eq!(visible_names(&pane), vec!["img1.jpg", "img2.jpg"]);
}

#[test]
fn reachability_seam_records_timeout_and_short_circuits_retry() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::new(),
        FakeReachability::default(),
    );
    let dead = unc_folder("offline", "share", &[]);
    let t0 = Instant::now();

    pane.navigate(dead.clone(), t0);
    assert_eq!(pane.reader().start_count(), 1);

    // Timeout at 15 s records the host as unreachable.
    pane.tick(t0 + TIMEOUT_AFTER);
    assert_eq!(pane.reachability().timeout_calls, 1);

    // Retry within 30 s fails immediately via reachability seam without starting a read.
    pane.retry(t0 + Duration::from_secs(16));
    assert_eq!(pane.reader().start_count(), 1);
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::Unreachable);
            assert!(err.offer_network_settings);
            assert_eq!(
                err.system_message.as_deref(),
                Some("Host timed out recently.")
            );
        }
        other => panic!("expected Failed(Unreachable), got {other:?}"),
    }

    // After 30 s expires, retry starts a new read and records reachable on success.
    let t_later = t0 + Duration::from_secs(46);
    pane.retry(t_later);
    assert_eq!(pane.reader().start_count(), 2);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dead, "ok.txt", Kind::File)]);
    pane.poll(t_later + Duration::from_millis(10));
    assert_eq!(pane.reachability().reachable_calls, 1);
    assert_eq!(pane.phase(), &PanePhase::Ready { location: dead });
}

#[test]
fn streaming_stalled_past_timeout_is_abandoned() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let share = unc_folder("nas", "huge", &[]);
    let t0 = Instant::now();

    pane.navigate(share.clone(), t0);
    let read = pane.reader().latest();
    read.push_batch(vec![make_entry(&share, "part1.bin", Kind::File)]);
    pane.poll(t0 + Duration::from_millis(50));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));

    // Stalls without Complete until 15 s.
    let u = pane.tick(t0 + TIMEOUT_AFTER);
    assert!(u.changed);
    assert!(read.is_cancelled());
    assert!(matches!(
        pane.phase(),
        PanePhase::Failed(ListingError {
            kind: ListingErrorKind::TimedOut,
            ..
        })
    ));
}

// --- Thin real adapter smoke test (one temp dir) ----------------------------

#[test]
fn real_adapter_smoke_lists_temp_dir() {
    use crate::address::{NoEnv, parse_address};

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

    let woken = Arc::new(AtomicBool::new(false));
    let w1 = Arc::clone(&woken);
    let w2 = Arc::clone(&woken);
    let reader = RealFolderReader::new(move || w1.store(true, Ordering::Release));
    let watcher = RealFolderWatcher::new(move || w2.store(true, Ordering::Release));

    let mut pane = PaneListing::new(reader, watcher);
    let start = Instant::now();
    pane.navigate(location.clone(), start);

    // Poll briefly until the background FolderRead completes.
    let deadline = Instant::now() + Duration::from_secs(5);
    while pane.phase().is_loading() && Instant::now() < deadline {
        pane.poll(Instant::now());
        if pane.phase().is_loading() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    let names = visible_names(&pane);
    let phase = pane.phase().clone();
    drop(pane);
    let _ = std::fs::remove_dir_all(&temp_dir);

    assert_eq!(phase, PanePhase::Ready { location });
    assert_eq!(names, vec!["alpha.txt", "beta.txt"]);
}
