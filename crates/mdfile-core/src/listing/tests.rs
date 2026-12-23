use super::*;
use crate::location::{FolderPath, PathRoot};
use mdshared_app::dirlist::{Change, Entry, Kind};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::LazyLock;

// --- Deterministic fake clock (no wall-clock progression in unit tests) -----

static CLOCK_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

fn at_ms(ms: u64) -> Instant {
    *CLOCK_EPOCH + Duration::from_millis(ms)
}

fn at_secs(secs: u64) -> Instant {
    *CLOCK_EPOCH + Duration::from_secs(secs)
}

// --- Helpers ----------------------------------------------------------------

fn local_folder(segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::Drive('C'),
        segments.iter().map(|s| (*s).to_string()).collect(),
    ))
}

fn drive_folder(letter: char, segments: &[&str]) -> Location {
    Location::folder(FolderPath::new(
        PathRoot::Drive(letter),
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

fn make_hidden_entry(folder: &Location, name: &str, kind: Kind) -> Entry {
    let mut entry = make_entry(folder, name, kind);
    entry.hidden = true;
    entry
}

fn visible_names<R, W, C>(pane: &PaneListing<R, W, C>) -> Vec<String>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    pane.visible_entries()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

// --- Fake Reader ------------------------------------------------------------

#[derive(Default)]
struct FakeReadState {
    events: VecDeque<ReaderEvent>,
    cancelled: bool,
}

#[derive(Clone)]
struct FakeReadController {
    view: CompactView,
    id: ReaderId,
    state: Rc<RefCell<FakeReadState>>,
}

impl FakeReadController {
    fn push_event(&self, event: ReaderEvent) {
        self.state.borrow_mut().events.push_back(event);
    }

    fn push_batch(&self, entries: Vec<Entry>) {
        self.push_event(ReaderEvent::FixtureBatch {
            id: self.id,
            entries,
        });
    }

    fn push_error(&self, error: io::Error) {
        self.push_event(ReaderEvent::Error { id: self.id, error });
    }

    fn complete_ok(&self, entries: Vec<Entry>) {
        let result = Ok(Snapshot::fixture(entries, &self.view));
        self.push_event(ReaderEvent::Complete {
            id: self.id,
            result,
        });
    }

    fn complete_err(&self, error: io::Error) {
        let kind = error.kind();
        let msg = error.to_string();
        self.push_event(ReaderEvent::Error {
            id: self.id,
            error: io::Error::new(kind, msg),
        });
        self.push_event(ReaderEvent::Complete {
            id: self.id,
            result: Err(error),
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

    fn cancel(&mut self) {
        let mut s = self.state.borrow_mut();
        s.cancelled = true;
        s.events.clear();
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

    fn prepare(&self, _: &Snapshot, _: CompactView) -> io::Result<ViewJob> {
        Err(io::ErrorKind::WouldBlock.into())
    }

    fn start_read(
        &mut self,
        path: &FolderPath,
        _options: BatchOptions,
        view: CompactView,
    ) -> io::Result<Self::Read> {
        if let Some(err) = self.fail_next_start.take() {
            return Err(err);
        }
        let id = ReaderId::new(self.next_id);
        self.next_id += 1;
        let state = Rc::new(RefCell::new(FakeReadState::default()));
        let controller = FakeReadController {
            view,
            id,
            state: Rc::clone(&state),
        };
        self.started.push((path.clone(), controller));
        Ok(FakeReadHandle { id, state })
    }
}

// --- Fake Async Watcher -----------------------------------------------------

#[derive(Default)]
struct FakeWatchState {
    signals: Vec<Signal>,
    dropped: bool,
}

struct FakePendingState {
    in_flight: bool,
    outcome: Option<io::Result<Rc<RefCell<FakeWatchState>>>>,
    cancelled: bool,
}

impl FakePendingState {
    fn new(in_flight: bool) -> Self {
        Self {
            in_flight,
            outcome: None,
            cancelled: false,
        }
    }
}

#[derive(Clone)]
struct FakeWatchController {
    options: WatchOptions,
    pending: Rc<RefCell<FakePendingState>>,
    watch: Rc<RefCell<FakeWatchState>>,
}

impl FakeWatchController {
    fn finish_ok(&self) {
        let mut s = self.pending.borrow_mut();
        s.in_flight = false;
        if !s.cancelled {
            s.outcome = Some(Ok(Rc::clone(&self.watch)));
        }
    }

    fn finish_err(&self, err: io::Error) {
        let mut s = self.pending.borrow_mut();
        s.in_flight = false;
        if !s.cancelled {
            s.outcome = Some(Err(err));
        }
    }

    /// Simulates a previously hung worker thread finally returning after cancellation.
    fn finish_hung(&self) {
        let mut s = self.pending.borrow_mut();
        s.in_flight = false;
        s.outcome = None;
    }

    fn is_pending_cancelled(&self) -> bool {
        self.pending.borrow().cancelled
    }

    fn push_signal(&self, signal: Signal) {
        self.watch.borrow_mut().signals.push(signal);
    }

    fn is_dropped(&self) -> bool {
        self.watch.borrow().dropped
    }
}

struct FakeWatchHandle {
    state: Rc<RefCell<FakeWatchState>>,
}

impl WatchHandle for FakeWatchHandle {
    fn take(&mut self) -> Vec<Signal> {
        let mut s = self.state.borrow_mut();
        std::mem::take(&mut s.signals)
    }
}

impl Drop for FakeWatchHandle {
    fn drop(&mut self) {
        self.state.borrow_mut().dropped = true;
    }
}

struct FakePendingWatch {
    state: Rc<RefCell<FakePendingState>>,
}

impl PendingWatch for FakePendingWatch {
    type Watch = FakeWatchHandle;

    fn poll_ready(&mut self) -> WatchStart<Self::Watch> {
        let mut s = self.state.borrow_mut();
        if s.cancelled {
            s.outcome = None;
            return WatchStart::Pending;
        }
        match s.outcome.take() {
            None => WatchStart::Pending,
            Some(Ok(watch_state)) => WatchStart::Ready(FakeWatchHandle { state: watch_state }),
            Some(Err(err)) => WatchStart::Failed(err),
        }
    }

    fn is_in_flight(&self) -> bool {
        self.state.borrow().in_flight
    }

    fn cancel(&mut self) {
        let mut s = self.state.borrow_mut();
        s.cancelled = true;
        s.outcome = None;
    }
}

struct FakeWatcher {
    /// When `true`, newly started watches immediately have `Ok` ready on the first poll
    /// (`in_flight = false`). Set to `false` to test async pending / hung registrations.
    auto_ready: bool,
    started: Vec<(FolderPath, FakeWatchController)>,
    fail_next_start: VecDeque<io::Error>,
}

impl FakeWatcher {
    fn new() -> Self {
        Self {
            auto_ready: true,
            started: Vec::new(),
            fail_next_start: VecDeque::new(),
        }
    }

    fn manual() -> Self {
        Self {
            auto_ready: false,
            started: Vec::new(),
            fail_next_start: VecDeque::new(),
        }
    }

    fn latest(&self) -> FakeWatchController {
        self.started.last().expect("watch started").1.clone()
    }

    fn start_count(&self) -> usize {
        self.started.len()
    }
}

impl FolderWatcher for FakeWatcher {
    type Watch = FakeWatchHandle;
    type Pending = FakePendingWatch;

    fn start_watch(
        &mut self,
        path: &FolderPath,
        options: WatchOptions,
    ) -> io::Result<WatchInit<Self::Pending>> {
        if let Some(err) = self.fail_next_start.pop_front() {
            return Err(err);
        }
        let watch = Rc::new(RefCell::new(FakeWatchState::default()));
        let pending = Rc::new(RefCell::new(FakePendingState::new(!self.auto_ready)));
        if self.auto_ready {
            pending.borrow_mut().outcome = Some(Ok(Rc::clone(&watch)));
        }
        let controller = FakeWatchController {
            options,
            pending: Rc::clone(&pending),
            watch,
        };
        self.started.push((path.clone(), controller));
        Ok(WatchInit::Started(FakePendingWatch { state: pending }))
    }
}

// --- Fake Reachability + Mapped-Drive Classifier ----------------------------

#[derive(Default)]
struct FakeReachability {
    remote_drives: HashSet<char>,
    blocked_until: Option<(Location, Instant, String)>,
    reachable_calls: usize,
    timeout_calls: usize,
}

impl FakeReachability {
    fn with_remote_drive(mut self, letter: char) -> Self {
        self.remote_drives.insert(letter.to_ascii_uppercase());
        self
    }

    fn block(&mut self, location: Location, until: Instant, reason: &str) {
        self.blocked_until = Some((location, until, reason.to_string()));
    }
}

impl Reachability for FakeReachability {
    fn is_remote(&self, location: &Location) -> bool {
        if location.is_network() {
            return true;
        }
        match location.as_folder().map(FolderPath::root) {
            Some(PathRoot::Drive(letter)) => self.remote_drives.contains(letter),
            _ => false,
        }
    }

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

// --- Core state-machine tests -----------------------------------------------

#[test]
fn load_stages_advance_at_exact_plan_timings() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let nas = unc_folder("nas", "media", &[]);
    let t0 = at_ms(0);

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
    assert!(!pane.phase().shows_progress_line());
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
fn finding4_previous_content_clears_at_150ms_and_early_batch_does_not_show_progress_line() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let alpha = local_folder(&["Alpha"]);
    let beta = local_folder(&["Beta"]);
    let gamma = local_folder(&["Gamma"]);

    // Load Alpha to Ready.
    pane.navigate(alpha.clone(), at_ms(0));
    pane.reader().latest().complete_ok(vec![
        make_entry(&alpha, "b.txt", Kind::File),
        make_entry(&alpha, "a.txt", Kind::File),
    ]);
    pane.poll(at_ms(5));
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt"]);

    // Navigate to Beta: previous content stays during 0..150 ms Quiet window.
    pane.navigate(beta.clone(), at_ms(20));
    pane.poll(at_ms(70)); // +50 ms
    assert!(pane.is_showing_previous());
    assert_eq!(pane.target_location(), Some(&beta));
    assert_eq!(pane.content_location(), Some(&alpha));
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt"]);
    assert!(!pane.phase().shows_progress_line());

    // At +150 ms with no rows: previous content MUST clear and thin progress line shows.
    pane.poll(at_ms(170)); // +150 ms
    assert!(!pane.is_showing_previous());
    assert!(pane.phase().shows_progress_line());
    assert_eq!(pane.content_location(), None);
    assert_eq!(pane.row_count(), 0);
    assert!(pane.listing().is_none());
    assert!(visible_names(&pane).is_empty());

    // At +200 ms: still cleared (previous folder is NOT shown).
    pane.poll(at_ms(220));
    assert_eq!(pane.content_location(), None);
    assert_eq!(pane.row_count(), 0);

    // First usable batch arrives: enters Streaming, shows arrival-order rows, no progress line.
    let beta_read = pane.reader().latest();
    beta_read.push_batch(vec![make_entry(&beta, "z.txt", Kind::File)]);
    let u = pane.poll(at_ms(230));
    assert!(u.changed);
    assert!(!pane.phase().shows_progress_line());
    assert!(pane.is_provisional());
    assert_eq!(pane.content_location(), Some(&beta));
    assert_eq!(visible_names(&pane), vec!["z.txt"]);

    // Second batch appends in arrival order (not per-entry sorted insertion).
    beta_read.push_batch(vec![make_entry(&beta, "a.txt", Kind::File)]);
    pane.poll(at_ms(250));
    assert_eq!(visible_names(&pane), vec!["z.txt", "a.txt"]);

    // Complete installs full sorted listing once.
    beta_read.complete_ok(vec![
        make_entry(&beta, "z.txt", Kind::File),
        make_entry(&beta, "m.txt", Kind::File),
        make_entry(&beta, "a.txt", Kind::File),
    ]);
    pane.poll(at_ms(260));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: beta.clone()
        }
    );
    assert!(!pane.is_provisional());
    assert_eq!(visible_names(&pane), vec!["a.txt", "m.txt", "z.txt"]);
    assert!(pane.is_watching());

    // Navigate to Gamma and receive a usable batch at +20 ms: enters Streaming immediately
    // WITHOUT turning on the progress line.
    pane.navigate(gamma.clone(), at_ms(300));
    pane.reader()
        .latest()
        .push_batch(vec![make_entry(&gamma, "fast.txt", Kind::File)]);
    pane.poll(at_ms(320)); // +20 ms
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));
    assert!(!pane.phase().shows_progress_line());
    assert_eq!(visible_names(&pane), vec!["fast.txt"]);
}

#[test]
fn cancelling_retry_discards_the_failed_targets_visibility_exception() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate_with_hidden(local_folder(&["projects"]), true, at_ms(0));
    pane.poll(at_secs(15));
    assert!(matches!(pane.phase(), PanePhase::Failed(_)));
    assert!(pane.show_hidden());
    pane.retry(at_secs(16));
    let retry = pane.reader().latest();
    assert!(pane.show_hidden());
    pane.cancel(at_secs(17));
    assert!(retry.is_cancelled());
    assert!(matches!(pane.phase(), PanePhase::Idle));
    assert!(!pane.show_hidden());
}

#[test]
fn retry_uses_failed_target_visibility_and_cancel_restores_committed_choice() {
    for reveal in [true, false] {
        let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
        let dir = local_folder(&["projects"]);
        let hidden = make_hidden_entry(&dir, "secret", Kind::File);
        pane.navigate_with_hidden(dir.clone(), !reveal, at_ms(0));
        pane.reader().latest().complete_ok(vec![hidden.clone()]);
        pane.poll(at_ms(10));

        pane.navigate_with_hidden(dir.clone(), reveal, at_ms(20));
        pane.reader()
            .latest()
            .complete_err(io::ErrorKind::PermissionDenied.into());
        pane.poll(at_ms(30));
        assert!(matches!(pane.phase(), PanePhase::Failed(_)));
        pane.retry(at_ms(40));
        let retry = pane.reader().latest();
        retry.push_batch(vec![hidden.clone()]);
        pane.poll(at_ms(50));
        assert_eq!(pane.row_count(), usize::from(reveal));
        retry.complete_ok(vec![hidden]);
        pane.poll(at_ms(60));
        assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
        assert_eq!(pane.show_hidden(), reveal);
        assert_eq!(pane.row_count(), usize::from(reveal));

        pane.navigate_with_hidden(dir, !reveal, at_ms(70));
        pane.cancel(at_ms(80));
        assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
        assert_eq!(pane.show_hidden(), reveal);
        assert_eq!(pane.row_count(), usize::from(reveal));
    }
}

#[test]
fn incoming_visibility_preserves_previous_rows_through_quiet_cancel_and_commit() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["projects"]);
    let visible = make_entry(&dir, "readme", Kind::File);
    let hidden = make_hidden_entry(&dir, "secret", Kind::File);
    let entries = vec![visible, hidden.clone()];
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(entries.clone());
    pane.poll(at_ms(10));
    pane.navigate_with_hidden(dir.clone(), true, at_ms(20));
    pane.poll(at_ms(169));
    assert!(pane.is_showing_previous());
    assert_eq!(visible_names(&pane), vec!["readme"]);
    assert!(!pane.displayed_view().unwrap().show_hidden);
    pane.poll(at_ms(170));
    assert!(pane.phase().shows_progress_line());
    assert_eq!(pane.row_count(), 0);
    pane.cancel(at_ms(180));
    assert!(!pane.show_hidden());
    assert_eq!(visible_names(&pane), vec!["readme"]);

    pane.navigate_with_hidden(dir.clone(), true, at_ms(200));
    let read = pane.reader().latest();
    read.push_batch(vec![hidden.clone()]);
    pane.poll(at_ms(210));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));
    assert_eq!(visible_names(&pane), vec!["secret"]);
    read.complete_ok(entries.clone());
    pane.poll(at_ms(220));
    assert_eq!(visible_names(&pane), vec!["readme", "secret"]);

    pane.navigate_with_hidden(dir, false, at_ms(230));
    let read = pane.reader().latest();
    read.push_batch(vec![hidden]);
    pane.poll(at_ms(240));
    assert!(pane.is_showing_previous());
    assert_eq!(visible_names(&pane), vec!["readme", "secret"]);
    read.complete_ok(entries);
    pane.poll(at_ms(250));
    assert_eq!(visible_names(&pane), vec!["readme"]);
    assert!(!pane.show_hidden());
}

#[test]
fn finding4_hidden_or_filtered_only_batches_are_not_usable_and_keep_loading_stages() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["HiddenOnly"]);
    pane.set_filter("report", at_ms(0));

    pane.navigate(dir.clone(), at_ms(0));
    let read = pane.reader().latest();

    // Batch 1: only hidden and non-matching entries -> 0 visible rows -> NOT usable.
    read.push_batch(vec![
        make_hidden_entry(&dir, "report-secret.txt", Kind::File),
        make_entry(&dir, "notes.txt", Kind::File),
    ]);
    pane.poll(at_ms(20));
    assert_eq!(
        pane.phase(),
        &PanePhase::Loading {
            target: dir.clone(),
            stage: LoadStage::Quiet,
            started_at: at_ms(0),
        }
    );
    assert_eq!(pane.row_count(), 0);

    // At 150 ms: enters ProgressLine (not Streaming!).
    pane.poll(at_ms(150));
    assert!(pane.phase().shows_progress_line());

    // At 2 s: enters Connecting (was NOT skipped by the unusable batch!).
    pane.poll(at_secs(2));
    assert_eq!(
        pane.phase().connecting_label().as_deref(),
        Some("Connecting to C:\\HiddenOnly…")
    );

    // At 2.5 s: a matching visible row arrives -> NOW enters Streaming.
    read.push_batch(vec![make_entry(&dir, "report-2026.pdf", Kind::File)]);
    pane.poll(at_ms(2_500));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));
    assert_eq!(visible_names(&pane), vec!["report-2026.pdf"]);

    // View changes during a scan never rebuild its partial index.
    pane.set_filter("", at_secs(3));
    assert!(pane.view_pending());
    assert_eq!(visible_names(&pane), vec!["report-2026.pdf"]);
    assert_eq!(pane.displayed_view().unwrap().filter, "report");
}

#[test]
fn finding1_async_watch_registration_never_blocks_and_drops_stale_watch() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::manual());
    let nas1 = unc_folder("nas1", "share1", &[]);
    let nas2 = unc_folder("nas2", "share2", &[]);

    pane.navigate(nas1.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas1, "a.txt", Kind::File)]);
    pane.poll(at_ms(20));

    // Listing is Ready immediately while watcher registration is still Pending off-thread.
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: nas1.clone()
        }
    );
    assert_eq!(
        pane.watch_status(),
        &WatchStatus::Pending {
            attempt: 1,
            started_at: at_ms(20),
        }
    );
    assert!(!pane.is_watching());
    assert_eq!(pane.next_deadline(), Some(at_ms(20) + WATCH_START_TIMEOUT));

    let pending1 = pane.watcher().latest();

    // Navigate away while nas1's watcher registration is still stuck Pending: never blocks!
    pane.navigate(nas2.clone(), at_ms(100));
    assert!(pending1.is_pending_cancelled());
    assert_eq!(pane.watch_status(), &WatchStatus::Inactive);

    // Late completion on nas1's cancelled registration is ignored.
    pending1.finish_ok();
    pane.poll(at_ms(110));
    assert!(!pane.is_watching());

    // Complete nas2 (different server), then finish nas2's async registration -> WatchStatus::Active.
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas2, "b.txt", Kind::File)]);
    pane.poll(at_ms(120));
    assert!(matches!(pane.watch_status(), WatchStatus::Pending { .. }));
    let pending2 = pane.watcher().latest();
    pending2.finish_ok();
    let u = pane.poll(at_ms(140));
    assert!(u.changed);
    assert_eq!(pane.watch_status(), &WatchStatus::Active);
    assert!(pane.is_watching());
    assert!(!pane.has_active_local_watch());
}

#[test]
fn finding1_and_8_local_watch_registration_timeout_and_bounded_retries_surface_failure() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::manual());
    let dir = local_folder(&["FlakyWatch"]);

    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "a.txt", Kind::File)]);
    pane.poll(at_ms(10));
    assert_eq!(pane.watcher().start_count(), 1);
    let w1 = pane.watcher().latest();
    assert!(!pane.has_active_local_watch());

    // Attempt 1 hangs until WATCH_START_TIMEOUT -> cancelled, Failed with retry scheduled.
    let t_timeout = at_ms(10) + WATCH_START_TIMEOUT;
    let u = pane.tick(t_timeout);
    assert!(u.changed);
    assert!(w1.is_pending_cancelled());
    assert!(!pane.has_active_local_watch());
    assert_eq!(
        pane.watch_status(),
        &WatchStatus::Failed {
            reason: "Watcher registration timed out.".to_string(),
            attempts: 1,
            next_retry_at: Some(t_timeout + WATCH_RETRY_DELAY),
        }
    );
    assert_eq!(pane.next_deadline(), Some(t_timeout + WATCH_RETRY_DELAY));

    // At retry deadline: attempt 2 starts automatically.
    let t_retry2 = t_timeout + WATCH_RETRY_DELAY;
    let u = pane.poll(t_retry2);
    assert!(u.changed);
    assert_eq!(pane.watcher().start_count(), 2);
    assert_eq!(
        pane.watch_status(),
        &WatchStatus::Pending {
            attempt: 2,
            started_at: t_retry2,
        }
    );

    // Attempt 2 fails asynchronously with an I/O error -> retry 3 scheduled.
    pane.watcher()
        .latest()
        .finish_err(io::Error::other("notify backend busy"));
    let t_fail2 = t_retry2 + Duration::from_millis(50);
    pane.poll(t_fail2);
    assert_eq!(
        pane.watch_status(),
        &WatchStatus::Failed {
            reason: "notify backend busy".to_string(),
            attempts: 2,
            next_retry_at: Some(t_fail2 + WATCH_RETRY_DELAY),
        }
    );

    // Attempt 3 fails synchronously in start_watch -> retries exhausted (next_retry_at: None).
    pane.watcher_mut().fail_next_start.push_back(io::Error::new(
        io::ErrorKind::WouldBlock,
        "64 watchers active",
    ));
    let t_retry3 = t_fail2 + WATCH_RETRY_DELAY;
    pane.poll(t_retry3);
    assert_eq!(
        pane.watch_status(),
        &WatchStatus::Failed {
            reason: "64 watchers active".to_string(),
            attempts: MAX_WATCH_START_ATTEMPTS,
            next_retry_at: None,
        }
    );
    assert_eq!(pane.next_deadline(), None);
    // Local listing stays usable in Ready while UI can surface live-watch unavailability.
    assert_eq!(pane.phase(), &PanePhase::Ready { location: dir });
    assert_eq!(visible_names(&pane), vec!["a.txt"]);
}

#[test]
fn rereview1_per_server_watch_cap_bounds_stuck_registrations_and_respects_reachability() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::manual(),
        FakeReachability::default(),
    );
    let nas_a = unc_folder("NAS", "shareA", &[]);
    let nas_b = unc_folder("nas", "shareB", &[]); // Same server key "unc:nas" (case-insensitive)
    let local = local_folder(&["Docs"]);

    // 1. Navigate to \\NAS\shareA -> Ready, watch registration starts and NEVER returns.
    pane.navigate(nas_a.clone(), at_secs(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas_a, "a.txt", Kind::File)]);
    pane.poll(at_ms(20));
    assert_eq!(pane.watcher().start_count(), 1);
    assert_eq!(pane.in_flight_watches_for_server("unc:nas"), 1);
    let stuck_watch = pane.watcher().latest();

    // 2. Navigate to \\nas\shareB while shareA's registration thread is still stuck.
    pane.navigate(nas_b.clone(), at_secs(1));
    assert!(stuck_watch.is_pending_cancelled());
    // Still counted as in-flight even after cancellation because worker hasn't returned!
    assert_eq!(pane.in_flight_watches_for_server("unc:nas"), 1);

    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas_b, "b.txt", Kind::File)]);
    pane.poll(at_ms(1_020));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: nas_b.clone()
        }
    );
    // MUST NOT spawn a second watch registration thread for "unc:nas"; defers in WaitingForSlot
    // without consuming a retry attempt!
    assert_eq!(pane.watcher().start_count(), 1);
    assert_eq!(
        pane.watch_status(),
        &WatchStatus::WaitingForSlot {
            next_attempt: 1,
            next_check_at: at_ms(1_020) + WATCH_SLOT_POLL_DELAY,
        }
    );

    // 3. Repeated slot re-checks respect the per-server bound, spawn ZERO new threads,
    //    and never burn the retry budget while the abandoned worker is still stuck.
    for step in 1..=5 {
        pane.poll(at_ms(1_020) + WATCH_SLOT_POLL_DELAY * step);
        assert_eq!(pane.watcher().start_count(), 1);
        assert!(matches!(
            pane.watch_status(),
            WatchStatus::WaitingForSlot {
                next_attempt: 1,
                ..
            }
        ));
    }

    // 4. Local folders are NOT blocked by the stuck NAS server.
    pane.navigate(local.clone(), at_secs(20));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&local, "local.txt", Kind::File)]);
    pane.poll(at_ms(20_010));
    assert_eq!(pane.watcher().start_count(), 2);
    pane.watcher().latest().finish_ok();
    pane.poll(at_ms(20_020));
    assert_eq!(pane.watch_status(), &WatchStatus::Active);

    // 5. Once the stuck worker finally returns, the server slot opens and new watches succeed.
    stuck_watch.finish_hung();
    pane.navigate(nas_b.clone(), at_secs(25));
    assert_eq!(pane.in_flight_watches_for_server("unc:nas"), 0);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas_b, "b.txt", Kind::File)]);
    pane.poll(at_ms(25_020));
    assert_eq!(pane.watcher().start_count(), 3);
    pane.watcher().latest().finish_ok();
    pane.poll(at_ms(25_030));
    assert_eq!(pane.watch_status(), &WatchStatus::Active);

    // 6. Watch retry checks Reachability::check: non-network failure schedules retry,
    //    then host becomes unreachable -> retry transitions to Disconnected without spawning.
    let nas_c = unc_folder("nas2", "shareC", &[]);
    pane.navigate(nas_c.clone(), at_secs(30));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas_c, "c.txt", Kind::File)]);
    pane.watcher_mut()
        .fail_next_start
        .push_back(io::Error::new(io::ErrorKind::WouldBlock, "busy"));
    pane.poll(at_ms(30_010));
    let starts_after_attempt1 = pane.watcher().start_count();
    assert!(matches!(
        pane.watch_status(),
        WatchStatus::Failed {
            attempts: 1,
            next_retry_at: Some(_),
            ..
        }
    ));

    pane.reachability_mut()
        .block(nas_c.clone(), at_secs(100), "Host marked unreachable.");
    let t_retry = at_ms(30_010) + WATCH_RETRY_DELAY;
    pane.poll(t_retry);
    assert_eq!(
        pane.watcher().start_count(),
        starts_after_attempt1,
        "retry must not call start_watch when Reachability::check rejects the host"
    );
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: nas_c,
            since: t_retry,
        }
    );
}

#[test]
fn rereview2_complete_returns_provisional_to_final_remap_for_streaming_selection() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["StreamRemap"]);

    pane.navigate(dir.clone(), at_ms(0));
    let read = pane.reader().latest();

    // Stream in arrival order: row 0 = z.txt, row 1 = gone.txt, row 2 = a.txt.
    read.push_batch(vec![
        make_entry(&dir, "z.txt", Kind::File),
        make_entry(&dir, "gone.txt", Kind::File),
        make_entry(&dir, "a.txt", Kind::File),
    ]);
    let u_batch = pane.poll(at_ms(10));
    assert!(u_batch.provisional_remap.is_none());
    assert_eq!(visible_names(&pane), vec!["z.txt", "gone.txt", "a.txt"]);

    // Complete delivers sorted [a.txt, m.txt, z.txt] (gone.txt disappeared mid-read).
    read.complete_ok(vec![
        make_entry(&dir, "z.txt", Kind::File),
        make_entry(&dir, "m.txt", Kind::File),
        make_entry(&dir, "a.txt", Kind::File),
    ]);
    let u_done = pane.poll(at_ms(20));
    assert_eq!(visible_names(&pane), vec!["a.txt", "m.txt", "z.txt"]);

    let prov = u_done
        .provisional_remap
        .as_ref()
        .expect("Streaming -> Ready must return a provisional_remap");
    assert_eq!(prov.len(), 3);
    assert_eq!(prov.get(0), Some(2)); // z.txt: provisional 0 -> final 2
    assert_eq!(prov.get(1), None); // gone.txt: removed before Complete
    assert_eq!(prov.get(2), Some(0)); // a.txt: provisional 2 -> final 0
    // Closure helper matches dirlist::Remap::mapping() for Selection::remap.
    let map = prov.mapping();
    assert_eq!(map(0), Some(2));
    assert_eq!(map(1), None);
    assert_eq!(map(2), Some(0));

    // Contrast: completing directly from Loading (no provisional rows shown) leaves
    // provisional_remap == None and uses remaps (committed -> final).
    pane.refresh(at_ms(30));
    pane.reader().latest().complete_ok(vec![
        make_entry(&dir, "a.txt", Kind::File),
        make_entry(&dir, "z.txt", Kind::File),
    ]);
    let u_direct = pane.poll(at_ms(40));
    assert!(u_direct.provisional_remap.is_none());
    assert_eq!(u_direct.remaps.len(), 1);
    assert_eq!(u_direct.remaps[0].get(0), Some(0)); // a.txt
    assert_eq!(u_direct.remaps[0].get(1), None); // m.txt removed
    assert_eq!(u_direct.remaps[0].get(2), Some(1)); // z.txt shifted 2 -> 1
}

/// A watch event can start a read while a view is being prepared. That read brings the new
/// settings in, so they are pending until it ends.
#[test]
fn a_view_taken_over_by_a_background_read_stays_pending() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Busy"]);
    let rows = || vec![make_entry(&dir, "a", Kind::File)];
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(rows());
    pane.poll(at_ms(1));
    assert!(!pane.view_pending());
    // A plain refresh is no change of view.
    pane.refresh_visible(at_ms(2));
    assert!(!pane.view_pending());
    pane.reader().latest().complete_ok(rows());
    pane.poll(at_ms(3));

    pane.set_show_hidden(true, at_ms(10));
    pane.refresh_visible(at_ms(11));
    assert!(!pane.displayed_view().unwrap().show_hidden);
    assert!(pane.view_pending());
    pane.reader().latest().complete_ok(rows());
    pane.poll(at_ms(12));
    assert!(pane.displayed_view().unwrap().show_hidden);
    assert!(!pane.view_pending());
}

#[test]
fn view_queue_pressure_backs_off_and_preserves_the_committed_rows() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Busy"]);
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "a", Kind::File)]);
    pane.poll(at_ms(1));
    pane.set_filter("no match", at_ms(10));
    assert_eq!(pane.next_deadline(), Some(at_ms(30)));
    for next in [30, 70, 150] {
        pane.poll(at_ms(next));
        assert_eq!(visible_names(&pane), vec!["a"]);
    }
    assert_eq!(pane.view_error().unwrap().kind(), io::ErrorKind::WouldBlock);
    assert!(!pane.view_pending());
    assert_eq!(pane.filter(), "");
    pane.set_show_hidden(true, at_ms(200));
    assert!(pane.view_pending());
    pane.navigate(dir, at_ms(201));
    assert!(!pane.view_pending());
    assert!(pane.view_error().is_none());
    assert!(pane.is_showing_previous());
    pane.cancel(at_ms(202));
    assert!(!pane.show_hidden());
}

#[test]
fn rereview4_remote_network_watch_failure_disconnects_while_local_and_non_network_stay_ready() {
    let reach = FakeReachability::default().with_remote_drive('Z');
    let mut pane = PaneListing::with_reachability(FakeReader::new(), FakeWatcher::manual(), reach);

    // 1. Remote UNC watch fails asynchronously with NetworkUnreachable -> Disconnected!
    let nas = unc_folder("nas", "media", &[]);
    pane.navigate(nas.clone(), at_secs(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas, "song.flac", Kind::File)]);
    pane.poll(at_ms(20));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: nas.clone()
        }
    );

    pane.watcher().latest().finish_err(io::Error::new(
        io::ErrorKind::NetworkUnreachable,
        "network unreachable",
    ));
    let drop_at = at_ms(50);
    pane.poll(drop_at);
    assert_eq!(pane.reachability().timeout_calls, 1);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: nas,
            since: drop_at,
        }
    );
    assert_eq!(pane.watch_status(), &WatchStatus::Inactive);
    assert_eq!(visible_names(&pane), vec!["song.flac"]);

    // 2. Mapped network drive watch hangs until WATCH_START_TIMEOUT -> Disconnected!
    let mapped = drive_folder('Z', &["Archive"]);
    pane.navigate(mapped.clone(), at_secs(40));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&mapped, "backup.zip", Kind::File)]);
    pane.poll(at_ms(40_020));
    let t_watch_timeout = at_ms(40_020) + WATCH_START_TIMEOUT;
    pane.tick(t_watch_timeout);
    assert_eq!(pane.reachability().timeout_calls, 2);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: mapped,
            since: t_watch_timeout,
        }
    );
    assert_eq!(pane.watch_status(), &WatchStatus::Inactive);
    assert_eq!(visible_names(&pane), vec!["backup.zip"]);

    // 3. Remote UNC watch fails with non-network error (PermissionDenied) -> stays Ready + WatchStatus::Failed.
    let nas2 = unc_folder("nas2", "readonly", &[]);
    pane.navigate(nas2.clone(), at_secs(100));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas2, "readme.txt", Kind::File)]);
    pane.poll(at_ms(100_020));
    pane.watcher().latest().finish_err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "watch not permitted",
    ));
    pane.poll(at_ms(100_050));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: nas2 });
    assert!(matches!(
        pane.watch_status(),
        WatchStatus::Failed { attempts: 1, .. }
    ));

    // 4. Local folder watch fails with TimedOut -> stays Ready + WatchStatus::Failed (never Disconnected).
    let local = local_folder(&["Local"]);
    pane.navigate(local.clone(), at_secs(120));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&local, "doc.md", Kind::File)]);
    pane.poll(at_ms(120_010));
    pane.watcher()
        .latest()
        .finish_err(io::Error::new(io::ErrorKind::TimedOut, "slow local driver"));
    pane.poll(at_ms(120_020));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: local });
    assert!(matches!(
        pane.watch_status(),
        WatchStatus::Failed { attempts: 1, .. }
    ));
}

#[test]
fn finding2_streaming_100k_reverse_ordered_entries_is_linear_time() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let big = local_folder(&["Big100k"]);
    let dir_path = big.as_folder().expect("folder").to_path_buf();

    pane.navigate(big.clone(), at_ms(0));
    let read = pane.reader().latest();

    const TOTAL: usize = 100_000;
    const BATCH: usize = 512;

    // Stream 100,000 entries in strictly reverse alphabetical order.
    let wall_start = Instant::now();
    let mut all_entries = Vec::with_capacity(TOTAL);
    let mut remaining = TOTAL;
    let mut t_ms = 10u64;
    while remaining > 0 {
        let count = remaining.min(BATCH);
        let mut batch = Vec::with_capacity(count);
        for _ in 0..count {
            remaining -= 1;
            let name = format!("file_{remaining:06}.txt");
            let entry = Entry {
                path: dir_path.join(&name),
                name,
                kind: Kind::File,
                size: remaining as u64,
                modified: None,
                created: None,
                hidden: false,
            };
            all_entries.push(entry.clone());
            batch.push(entry);
        }
        read.push_batch(batch);
        pane.poll(at_ms(t_ms));
        t_ms += 1;
    }
    let stream_elapsed = wall_start.elapsed();

    // Linear streaming of 100,000 reverse-ordered entries must complete well within a couple
    // seconds even in unoptimized debug builds (quadratic insertion takes minutes).
    assert!(
        stream_elapsed < Duration::from_secs(5),
        "streaming 100,000 reverse-ordered entries took {stream_elapsed:?} (expected linear time)"
    );
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));
    assert_eq!(pane.row_count(), TOTAL);
    // Arrival order preserved during Streaming (no per-entry sort).
    assert_eq!(
        pane.row(0).and_then(|e| e.name.to_str()),
        Some("file_099999.txt")
    );
    assert_eq!(
        pane.row(TOTAL - 1).and_then(|e| e.name.to_str()),
        Some("file_000000.txt")
    );

    // Complete installs the sorted listing once.
    read.complete_ok(all_entries);
    let u = pane.poll(at_ms(t_ms + 10));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: big });
    assert_eq!(pane.row_count(), TOTAL);
    assert_eq!(
        pane.row(0).and_then(|e| e.name.to_str()),
        Some("file_000000.txt")
    );
    assert_eq!(
        pane.row(TOTAL - 1).and_then(|e| e.name.to_str()),
        Some("file_099999.txt")
    );
    let prov = u.provisional_remap.expect("provisional remap");
    assert_eq!(prov.get(0), Some(TOTAL - 1));
    assert_eq!(prov.get(TOTAL - 1), Some(0));
}

#[test]
fn finding3_cancel_preserves_exact_validity_for_incomplete_and_disconnected_content() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let a = local_folder(&["PartialA"]);
    let b = local_folder(&["TargetB"]);

    // Case 1: Stream A (1 batch only, incomplete), navigate to B, cancel B before first batch.
    // A MUST NOT be promoted to Ready or watched with missing entries; it reloads A cleanly.
    pane.navigate(a.clone(), at_ms(0));
    pane.reader()
        .latest()
        .push_batch(vec![make_entry(&a, "partial.txt", Kind::File)]);
    pane.poll(at_ms(10));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));

    pane.navigate(b.clone(), at_ms(20));
    assert!(pane.is_showing_previous());
    assert!(pane.is_provisional());
    assert_eq!(visible_names(&pane), vec!["partial.txt"]);

    let u = pane.cancel(at_ms(50));
    assert!(u.changed);
    assert!(
        !matches!(pane.phase(), PanePhase::Ready { .. }),
        "incomplete A must never be promoted to Ready"
    );
    assert!(!pane.is_watching());
    assert_eq!(
        pane.phase(),
        &PanePhase::Loading {
            target: a.clone(),
            stage: LoadStage::Quiet,
            started_at: at_ms(50),
        }
    );

    // Cancelling that reload (no valid previous content left) goes to Idle.
    pane.cancel(at_ms(60));
    assert_eq!(pane.phase(), &PanePhase::Idle);

    // Case 2: Disconnected remote share -> retry -> cancel retry -> stays Disconnected
    // with original `since` timestamp and no active watcher.
    let share = unc_folder("nas", "media", &[]);
    pane.navigate(share.clone(), at_secs(1));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&share, "clip.mp4", Kind::File)]);
    pane.poll(at_ms(1_020));
    assert!(pane.is_watching());

    let drop_time = at_secs(5);
    pane.watcher().latest().push_signal(Signal::Lost);
    pane.poll(drop_time);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: share.clone(),
            since: drop_time,
        }
    );

    // Retry reaches Connecting, then user cancels -> MUST restore Disconnected (not Ready!).
    pane.retry(at_secs(6));
    pane.tick(at_secs(8));
    assert!(pane.phase().connecting_label().is_some());

    pane.cancel(at_secs(9));
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: share,
            since: drop_time,
        }
    );
    assert!(!pane.is_watching());
    assert_eq!(pane.watch_status(), &WatchStatus::Inactive);
    assert_eq!(visible_names(&pane), vec!["clip.mp4"]);
}

#[test]
fn finding5_same_folder_refresh_and_rescan_preserve_path_based_remaps() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Work"]);

    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(vec![
        make_entry(&dir, "a.txt", Kind::File),
        make_entry(&dir, "b.txt", Kind::File),
        make_entry(&dir, "c.txt", Kind::File),
    ]);
    pane.poll(at_ms(10));
    assert_eq!(visible_names(&pane), vec!["a.txt", "b.txt", "c.txt"]);

    // Same-folder refresh WITH streamed batches before Complete:
    // b.txt was removed, d.txt was added, a.txt stays at 0, c.txt moves 2 -> 1.
    pane.refresh(at_ms(20));
    let refresh_read = pane.reader().latest();
    refresh_read.push_batch(vec![
        make_entry(&dir, "c.txt", Kind::File),
        make_entry(&dir, "a.txt", Kind::File),
    ]);
    pane.poll(at_ms(30));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));

    refresh_read.complete_ok(vec![
        make_entry(&dir, "a.txt", Kind::File),
        make_entry(&dir, "c.txt", Kind::File),
        make_entry(&dir, "d.txt", Kind::File),
    ]);
    let u = pane.poll(at_ms(40));
    assert_eq!(
        u.remaps.len(),
        1,
        "should not prepend an all-None set_folder remap"
    );
    // Committed -> final remap:
    let remap = &u.remaps[0];
    assert_eq!(remap.get(0), Some(0)); // a.txt
    assert_eq!(remap.get(1), None); // b.txt removed
    assert_eq!(remap.get(2), Some(1)); // c.txt shifted 2 -> 1
    // Provisional -> final remap (provisional was [c.txt, a.txt]):
    let prov = u.provisional_remap.expect("provisional remap");
    assert_eq!(prov.get(0), Some(1)); // c.txt: provisional 0 -> final 1
    assert_eq!(prov.get(1), Some(0)); // a.txt: provisional 1 -> final 0

    // Same-folder watcher Rescan (without snapshot) also preserves path-based remaps.
    pane.watcher().latest().push_signal(Signal::Rescan);
    pane.poll(at_ms(60));
    let rescan_read = pane.reader().latest();
    rescan_read.push_batch(vec![make_entry(&dir, "0_first.txt", Kind::File)]);
    pane.poll(at_ms(70));
    rescan_read.complete_ok(vec![
        make_entry(&dir, "0_first.txt", Kind::File),
        make_entry(&dir, "a.txt", Kind::File),
        make_entry(&dir, "c.txt", Kind::File),
        make_entry(&dir, "d.txt", Kind::File),
    ]);
    let u = pane.poll(at_ms(80));
    assert_eq!(u.remaps.len(), 1);
    let remap = &u.remaps[0];
    assert_eq!(remap.get(0), Some(1)); // a.txt shifted 0 -> 1
    assert_eq!(remap.get(1), Some(2)); // c.txt shifted 1 -> 2
    assert_eq!(remap.get(2), Some(3)); // d.txt shifted 2 -> 3
}

#[test]
fn finding6_mapped_network_drive_gets_remote_watcher_and_disconnect_behaviour() {
    let reach = FakeReachability::default().with_remote_drive('Z');
    let mut pane = PaneListing::with_reachability(FakeReader::new(), FakeWatcher::new(), reach);
    let mapped = drive_folder('Z', &["Media"]);

    assert!(!mapped.is_network(), "Location::is_network only knows UNC");
    assert!(pane.reachability().is_remote(&mapped));

    pane.navigate(mapped.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&mapped, "movie.mkv", Kind::File)]);
    pane.poll(at_ms(20));

    // Watcher periodic reconcile MUST be disabled for mapped network drive Z:\Media.
    let watch = pane.watcher().latest();
    assert!(pane.reconcile_at.is_none());
    assert_eq!(watch.options.remote_key.as_deref(), Some("drive:Z"));

    // Watcher Lost MUST enter Disconnected (not trigger a local reload).
    let drop_time = at_secs(10);
    watch.push_signal(Signal::Lost);
    pane.poll(drop_time);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: mapped.clone(),
            since: drop_time,
        }
    );
    assert_eq!(visible_names(&pane), vec!["movie.mkv"]);

    // I/O NotFound error on mapped network drive offers network settings.
    pane.navigate(drive_folder('Z', &["Gone"]), at_secs(12));
    pane.reader().latest().complete_err(io::Error::new(
        io::ErrorKind::NotFound,
        "network path not found",
    ));
    pane.poll(at_ms(12_020));
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::NotFound);
            assert!(err.offer_network_settings);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn finding7_os_reported_timeout_and_network_errors_record_timeout_in_reachability() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::new(),
        FakeReachability::default(),
    );
    let nas1 = unc_folder("nas", "slow1", &[]);
    let nas2 = unc_folder("nas", "slow2", &[]);

    // Case 1: OS TimedOut from Complete/take_checked records timeout and short-circuits retry.
    pane.navigate(nas1.clone(), at_secs(0));
    pane.reader()
        .latest()
        .complete_err(io::Error::new(io::ErrorKind::TimedOut, "semaphore timeout"));
    pane.poll(at_secs(1));
    assert_eq!(pane.reachability().timeout_calls, 1);
    assert!(matches!(
        pane.phase(),
        PanePhase::Failed(ListingError {
            kind: ListingErrorKind::TimedOut,
            offer_network_settings: true,
            ..
        })
    ));

    let starts_before = pane.reader().start_count();
    pane.retry(at_secs(2));
    assert_eq!(
        pane.reader().start_count(),
        starts_before,
        "retry within 30 s must short-circuit via reachability cache"
    );
    assert!(matches!(
        pane.phase(),
        PanePhase::Failed(ListingError {
            kind: ListingErrorKind::Unreachable,
            ..
        })
    ));

    // Case 2: OS HostUnreachable from start_read records timeout too.
    pane.reader_mut().fail_next_start = Some(io::Error::new(
        io::ErrorKind::HostUnreachable,
        "host unreachable",
    ));
    pane.navigate(nas2.clone(), at_secs(3));
    assert_eq!(pane.reachability().timeout_calls, 2);
    assert!(matches!(
        pane.phase(),
        PanePhase::Failed(ListingError {
            kind: ListingErrorKind::Unreachable,
            offer_network_settings: true,
            ..
        })
    ));
}

#[test]
fn empty_folder_completes_without_batches_and_clears_previous_content() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let alpha = local_folder(&["Alpha"]);
    let empty = local_folder(&["Empty"]);

    pane.navigate(alpha.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&alpha, "only.txt", Kind::File)]);
    pane.poll(at_ms(5));
    assert_eq!(visible_names(&pane), vec!["only.txt"]);

    pane.navigate(empty.clone(), at_ms(10));
    pane.reader().latest().complete_ok(Vec::new());
    pane.poll(at_ms(12));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: empty.clone()
        }
    );
    assert_eq!(pane.content_location(), Some(&empty));
    assert!(pane.is_empty());
}

#[test]
fn generations_map_read_id_and_drop_stale_read_and_watch_events() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let slow = local_folder(&["Slow"]);
    let fast = local_folder(&["Fast"]);

    pane.navigate(slow.clone(), at_ms(0));
    let gen1 = pane.generation();
    let read1 = pane.reader().latest();
    assert_eq!(gen1.get(), 1);
    assert_eq!(pane.generation_for_read(read1.id), Some(gen1));

    // Navigate away before gen1 completes.
    pane.navigate(fast.clone(), at_ms(20));
    let gen2 = pane.generation();
    let read2 = pane.reader().latest();
    assert_eq!(gen2.get(), 2);
    assert!(read1.is_cancelled());
    assert_eq!(pane.generation_for_read(read1.id), None);
    assert_eq!(pane.generation_for_read(read2.id), Some(gen2));

    // Inject stale events carrying read1's ID into the active queue: all must be dropped.
    read2.push_event(ReaderEvent::FixtureBatch {
        id: read1.id,
        entries: vec![make_entry(&slow, "stale.txt", Kind::File)],
    });
    read2.push_event(ReaderEvent::Error {
        id: read1.id,
        error: io::Error::new(io::ErrorKind::PermissionDenied, "stale error"),
    });
    read2.push_event(ReaderEvent::Complete {
        id: read1.id,
        result: Err(io::ErrorKind::Interrupted.into()),
    });
    let u = pane.poll(at_ms(30));
    assert!(!u.changed);
    assert_eq!(pane.dropped_stale_events(), 3);
    assert!(pane.is_empty());

    // Complete gen2 normally.
    read2.complete_ok(vec![make_entry(&fast, "fresh.txt", Kind::File)]);
    pane.poll(at_ms(40));
    assert_eq!(visible_names(&pane), vec!["fresh.txt"]);

    // Stale watcher report tagged with gen1 is dropped.
    let stale_watch = pane.handle_watch_report(
        gen1,
        vec![Signal::Changed(Change::Created(make_entry(
            &fast,
            "ghost.txt",
            Kind::File,
        )))],
        at_ms(50),
    );
    assert!(!stale_watch.changed);
    assert_eq!(pane.dropped_stale_events(), 4);
    assert_eq!(visible_names(&pane), vec!["fresh.txt"]);
    assert!(!pane.had_item_error());
    assert!(!pane.invalidated_or_replaced());
}

#[test]
fn same_count_background_replacement_is_observable_after_completion() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Stable"]);
    pane.navigate(dir.clone(), at_ms(0));
    let generation = pane.generation();
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "before", Kind::File)]);
    pane.poll(at_ms(1));
    assert!(!pane.invalidated_or_replaced());
    pane.refresh_visible(at_ms(2));
    assert!(pane.active_read_id().is_some());
    assert!(pane.invalidated_or_replaced());
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "after", Kind::File)]);
    pane.poll(at_ms(3));
    assert_eq!(pane.generation(), generation);
    assert_eq!(visible_names(&pane), ["after"]);
    assert!(pane.active_read_id().is_none());
    assert!(pane.invalidated_or_replaced());
    pane.navigate(local_folder(&["Next"]), at_ms(4));
    assert!(!pane.invalidated_or_replaced());
}

#[test]
fn single_entry_error_continues_while_folder_open_error_fails() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Mixed"]);
    let denied = local_folder(&["System Volume Information"]);

    // Single unreadable entry emits Error, then Batch + Complete(Ok) succeeds.
    pane.navigate(dir.clone(), at_ms(0));
    let r1 = pane.reader().latest();
    r1.push_error(io::Error::new(io::ErrorKind::PermissionDenied, "one entry"));
    r1.push_batch(vec![make_entry(&dir, "good.txt", Kind::File)]);
    r1.complete_ok(vec![make_entry(&dir, "good.txt", Kind::File)]);
    pane.poll(at_ms(10));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: dir });
    assert_eq!(visible_names(&pane), vec!["good.txt"]);
    assert!(pane.had_item_error());

    // Folder-open PermissionDenied fails with "Open in Explorer" hint.
    pane.navigate(denied.clone(), at_ms(20));
    assert!(!pane.had_item_error());
    pane.reader().latest().complete_err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Access is denied.",
    ));
    pane.poll(at_ms(25));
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
    pane.navigate(local_folder(&["Missing"]), at_ms(30));
    match pane.phase() {
        PanePhase::Failed(err) => {
            assert_eq!(err.kind, ListingErrorKind::NotFound);
            assert!(err.system_message.is_some());
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn cancel_during_connecting_restores_ready_folder_or_returns_idle() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let local = local_folder(&["Docs"]);
    let slow = unc_folder("nas", "slow", &[]);

    // Cancel from Idle -> Idle.
    pane.navigate(slow.clone(), at_secs(0));
    let r0 = pane.reader().latest();
    pane.tick(at_secs(2));
    assert!(pane.phase().connecting_label().is_some());
    let u = pane.cancel(at_secs(2));
    assert!(u.changed);
    assert!(r0.is_cancelled());
    assert_eq!(pane.phase(), &PanePhase::Idle);

    // Load local folder, then navigate to slow share and cancel at Connecting -> restores local.
    pane.navigate(local.clone(), at_secs(3));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&local, "notes.md", Kind::File)]);
    pane.poll(at_ms(3_005));
    assert_eq!(
        pane.phase(),
        &PanePhase::Ready {
            location: local.clone()
        }
    );

    pane.navigate(slow, at_secs(4));
    let r2 = pane.reader().latest();
    pane.tick(at_secs(6));
    assert!(pane.phase().connecting_label().is_some());
    assert_eq!(pane.row_count(), 0); // Previous content cleared at 150 ms.

    let u = pane.cancel(at_secs(7));
    assert!(u.changed);
    assert!(r2.is_cancelled());
    assert_eq!(pane.phase(), &PanePhase::Ready { location: local });
    assert_eq!(visible_names(&pane), vec!["notes.md"]);
    pane.poll(at_ms(7_001));
    assert!(pane.is_watching());
    assert!(pane.has_active_local_watch());
}

#[test]
fn review_background_pressure_keeps_rows_and_retries_the_invalidation() {
    let dir = local_folder(&["busy"]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "old", Kind::File)]);
    pane.poll(at_ms(1));
    let watch = pane.watcher().latest();
    pane.reader_mut().fail_next_start = Some(io::ErrorKind::WouldBlock.into());
    watch.push_signal(Signal::Rescan);
    pane.poll(at_ms(10));
    assert_eq!(visible_names(&pane), ["old"]);
    assert!(pane.is_watching());
    let retry = pane.next_deadline().unwrap();
    assert!(retry > at_ms(10) && retry < at_secs(2));
    watch.push_signal(Signal::Rescan);
    pane.poll(at_ms(11));
    assert_eq!(pane.reader().start_count(), 1);
    pane.tick(retry);
    assert_eq!(pane.reader().start_count(), 2);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "new", Kind::File)]);
    pane.poll(retry);
    assert_eq!(visible_names(&pane), ["new"]);
    assert!(!watch.is_dropped());
}

#[test]
fn review_disposal_pressure_has_bounded_retries_without_tearing_down_watch() {
    let dir = local_folder(&["large"]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "kept", Kind::File)]);
    pane.poll(at_ms(1));
    let watch = pane.watcher().latest();
    watch.push_signal(Signal::Rescan);
    let mut now = at_ms(10);
    pane.poll(now);
    for attempt in 0..4 {
        let read = pane.reader().latest();
        read.push_event(ReaderEvent::Complete {
            id: read.id,
            result: Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "disposal credit exhausted",
            )),
        });
        pane.poll(now);
        assert_eq!(visible_names(&pane), ["kept"]);
        assert!(pane.is_watching());
        let next = pane.next_deadline().unwrap();
        assert!(next > now);
        if attempt == 3 {
            assert!(next >= at_secs(30));
            assert_eq!(pane.refresh_error().unwrap().kind, ListingErrorKind::Busy);
        } else {
            assert!(next < at_secs(5));
            pane.tick(next);
            now = next;
        }
    }
    assert_eq!(pane.reader().start_count(), 5);
    assert!(!watch.is_dropped());
    watch.push_signal(Signal::Rescan);
    pane.poll(at_secs(2));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_secs(3));
    assert!(pane.refresh_error().is_none());
    assert!(pane.is_empty());
}

#[test]
fn review_network_error_during_scan_rejects_later_success() {
    for background in [false, true] {
        let dir = unc_folder("nas", "media", &[]);
        let mut pane = PaneListing::with_reachability(
            FakeReader::new(),
            FakeWatcher::new(),
            FakeReachability::default(),
        );
        pane.navigate(dir.clone(), at_ms(0));
        if background {
            pane.reader()
                .latest()
                .complete_ok(vec![make_entry(&dir, "kept", Kind::File)]);
            pane.poll(at_ms(1));
            assert!(pane.active_read_id().is_some());
        }
        let scan = pane.reader().latest();
        let partial = make_entry(&dir, "partial", Kind::File);
        scan.push_batch(vec![partial.clone()]);
        pane.poll(at_ms(3));
        scan.push_error(io::ErrorKind::ConnectionReset.into());
        scan.push_batch(vec![partial.clone()]);
        scan.complete_ok(vec![partial]);
        let update = pane.poll(at_ms(4));
        assert!(scan.is_cancelled());
        assert_eq!(pane.reachability().timeout_calls, 1);
        assert_eq!(pane.reachability().reachable_calls, usize::from(background));
        assert!(update.remaps.is_empty() && update.provisional_remap.is_none());
        if background {
            assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
            assert_eq!(visible_names(&pane), ["kept"]);
        } else {
            assert!(matches!(
                pane.phase(),
                PanePhase::Failed(ListingError {
                    kind: ListingErrorKind::Unreachable,
                    ..
                })
            ));
            assert!(pane.is_empty());
        }
    }
}

#[test]
fn remap_retires_stream_refresh_pending_and_active_watch_before_old_outcomes() {
    use crate::sidebar::DriveUpdate;
    let z = drive_folder('Z', &["media"]);
    for stage in 0..4 {
        let mut pane = PaneListing::with_reachability(
            FakeReader::new(),
            FakeWatcher::manual(),
            FakeReachability::default().with_remote_drive('Z'),
        );
        pane.navigate(z.clone(), at_ms(0));
        let old = pane.reader().latest();
        let rows = || vec![make_entry(&z, "old", Kind::File)];
        if stage == 0 {
            old.push_batch(rows())
        } else {
            old.complete_ok(rows())
        }
        pane.poll(at_ms(1));
        let watch = (stage != 0).then(|| pane.watcher().latest());
        if stage >= 2 {
            watch.as_ref().unwrap().finish_ok();
            pane.poll(at_ms(2));
        }
        let retired = pane.reader().latest();
        let generation = pane.generation();
        assert!(pane.drives_changed(&DriveUpdate::replacement('Z', true), at_ms(3)));
        assert_ne!(pane.generation(), generation);
        assert_eq!(pane.row_count(), 0);
        assert!(pane.phase().is_loading());
        if stage != 1 {
            assert!(retired.is_cancelled())
        }
        if let Some(w) = watch {
            if stage == 1 {
                assert!(w.is_pending_cancelled());
                w.finish_err(io::ErrorKind::TimedOut.into());
            } else {
                assert!(w.is_dropped())
            }
        }
        if stage == 3 {
            retired.complete_err(io::ErrorKind::TimedOut.into())
        } else {
            retired.complete_ok(rows())
        }
        pane.handle_watch_report(generation, vec![Signal::Lost], at_ms(4));
        pane.poll(at_ms(5));
        assert!(pane.phase().is_loading());
        assert_eq!(pane.row_count(), 0);
        pane.reader()
            .latest()
            .complete_ok(vec![make_entry(&z, "new", Kind::File)]);
        pane.poll(at_ms(6));
        assert_eq!(visible_names(&pane), ["new"]);
    }
}

#[test]
fn replaced_drive_requires_explicit_open_or_confirmed_arrival() {
    use crate::sidebar::DriveUpdate;
    for arrival in [false, true] {
        let mut pane = PaneListing::with_reachability(
            FakeReader::new(),
            FakeWatcher::manual(),
            FakeReachability::default().with_remote_drive('Z'),
        );
        let z = drive_folder('Z', &["media"]);
        pane.navigate(z.clone(), at_ms(0));
        pane.drives_changed(&DriveUpdate::replacement('Z', false), at_ms(1));
        pane.recover_remote(at_secs(1));
        pane.retry(at_secs(2));
        pane.poll(at_secs(60));
        pane.drives_changed(&DriveUpdate::replacement('X', true), at_secs(61));
        assert_eq!(pane.reader().start_count(), 1);
        assert!(matches!(pane.phase(), PanePhase::Failed(_)));
        if arrival {
            pane.drives_changed(&DriveUpdate::replacement('Z', true), at_secs(62));
        } else {
            pane.refresh_visible(at_secs(62));
        }
        assert_eq!(pane.reader().start_count(), 2);
        pane.cancel(at_secs(63));
        pane.recover_remote(at_secs(64));
        assert_eq!(pane.reader().start_count(), 2);
        assert!(matches!(pane.phase(), PanePhase::Idle));
    }
}

#[test]
fn split_remap_cancels_old_registration_before_rediscovery_and_reloads_once() {
    use crate::sidebar::DriveUpdate;
    let z = drive_folder('Z', &["media"]);
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::manual(),
        FakeReachability::default().with_remote_drive('Z'),
    );
    pane.navigate(z.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&z, "old", Kind::File)]);
    pane.poll(at_ms(1));
    let old = pane.watcher().latest();
    assert!(!pane.drives_changed(&DriveUpdate::replacement('X', true), at_ms(2)));
    assert!(!old.is_pending_cancelled());
    assert!(pane.drives_changed(&DriveUpdate::replacement('Z', false), at_ms(3)));
    assert!(old.is_pending_cancelled());
    assert_eq!(pane.in_flight_watches_for_server("drive:Z"), 1);
    assert_eq!(pane.row_count(), 0);
    assert_eq!(pane.reader().start_count(), 1);
    old.finish_ok();
    pane.poll(at_ms(4));
    assert!(!pane.is_watching());
    assert!(pane.drives_changed(&DriveUpdate::replacement('Z', true), at_ms(5)));
    assert_eq!(pane.reader().start_count(), 2);
    assert!(pane.phase().is_loading());
}

#[test]
fn remap_during_navigation_never_restores_old_letter_on_cancel() {
    use crate::sidebar::DriveUpdate;
    let z = drive_folder('Z', &["old"]);
    for letter in ['C', 'Z'] {
        let mut pane = PaneListing::with_reachability(
            FakeReader::new(),
            FakeWatcher::manual(),
            FakeReachability::default().with_remote_drive('Z'),
        );
        pane.navigate(z.clone(), at_ms(0));
        pane.reader()
            .latest()
            .complete_ok(vec![make_entry(&z, "old", Kind::File)]);
        pane.poll(at_ms(1));
        pane.navigate(drive_folder(letter, &["new"]), at_ms(2));
        assert!(pane.is_showing_previous());
        let pending = pane.reader().latest();
        pane.drives_changed(&DriveUpdate::replacement('Z', true), at_ms(3));
        assert!(!pane.is_showing_previous());
        assert_eq!(pending.is_cancelled(), letter == 'Z');
        pane.cancel(at_ms(4));
        assert!(matches!(pane.phase(), PanePhase::Idle));
        assert_eq!(pane.row_count(), 0);
    }
}

#[test]
fn review_read_and_watch_failures_use_mapping_at_admission() {
    use crate::net::{MappedDriveTable, ReachabilityCache, ServerKey};
    let drives = std::sync::Arc::new(MappedDriveTable::default());
    let cache = ReachabilityCache::new(drives.clone());
    let z = drive_folder('Z', &[]);
    for watch in [false, true] {
        drives.set_mapped_unc('Z', "old");
        let mut pane =
            PaneListing::with_reachability(FakeReader::new(), FakeWatcher::manual(), cache.clone());
        let start = if watch { at_secs(60) } else { at_secs(0) };
        pane.navigate(z.clone(), start);
        if watch {
            pane.reader().latest().complete_ok(vec![]);
            pane.poll(start);
        }
        drives.set_mapped_unc('Z', "new");
        let end = start + TIMEOUT_AFTER + WATCH_START_TIMEOUT;
        pane.tick(end);
        assert!(cache.check_location(&z, end).is_none());
        assert!(cache.check_server(&ServerKey::unc("old"), end).is_some());
    }
}

#[test]
fn review_dirty_quarantined_refresh_resumes_deferred_view() {
    let cache = crate::net::ReachabilityCache::unc_only();
    let dir = unc_folder("nas", "media", &[]);
    let mut pane =
        PaneListing::with_reachability(FakeReader::new(), FakeWatcher::new(), cache.clone());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_ms(1));
    let watch = pane.watcher().latest();
    watch.push_signal(Signal::Rescan);
    pane.poll(at_ms(3));
    pane.set_filter("txt", at_ms(4));
    cache.record_timeout_location(&unc_folder("nas", "other", &[]), at_ms(5));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "fresh.txt", Kind::File)]);
    pane.poll(at_ms(6));
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    assert_eq!(pane.reader().start_count(), 2);
    assert_eq!(visible_names(&pane), ["fresh.txt"]);
    // Fake view submission returns WouldBlock; the retry proves it was requested.
    assert!(pane.view_pending());
    assert!(pane.next_deadline().is_some());
}

#[test]
fn review_periodic_local_renewal_replaces_silent_watch_despite_recent_changes() {
    let dir = local_folder(&["silent"]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_ms(1));
    let silent = pane.watcher().latest();
    silent.push_signal(Signal::Rescan);
    pane.poll(at_secs(28));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_secs(29));
    pane.poll(at_secs(31));
    pane.poll(at_secs(32));
    assert_eq!(pane.watcher().start_count(), 2);
    assert!(silent.is_dropped());
    for now in [at_ms(32_500), at_secs(33)] {
        assert!(pane.active_read_id().is_some());
        pane.reader().latest().complete_ok(vec![]);
        pane.poll(now);
    }
    let before = pane.reader().start_count();
    pane.watcher().latest().push_signal(Signal::Rescan);
    pane.poll(at_secs(34));
    assert_eq!(pane.reader().start_count(), before + 1);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "new", Kind::File)]);
    pane.poll(at_secs(35));
    assert_eq!(visible_names(&pane), ["new"]);
}

#[test]
fn renewal_catches_mutation_queued_on_retiring_watch_after_scan() {
    let dir = local_folder(&["renew"]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::manual());
    pane.navigate(dir.clone(), at_secs(0));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_ms(1));
    let old = pane.watcher().latest();
    old.finish_ok();
    pane.poll(at_secs(1));
    pane.tick(at_secs(31));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_secs(32));
    let before = pane.reader().start_count();
    old.push_signal(Signal::Rescan);
    pane.watcher().latest().finish_ok();
    pane.poll(at_secs(33));
    assert!(old.is_dropped());
    assert_eq!(pane.reader().start_count(), before + 1);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "arrived", Kind::File)]);
    pane.poll(at_secs(34));
    assert_eq!(visible_names(&pane), ["arrived"]);
    assert_eq!(pane.watcher().start_count(), 2);
}

#[test]
fn immediate_watch_losses_after_successful_catchups_do_not_poll_remote_forever() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate(unc_folder("nas", "music", &[]), at_secs(0));
    for start in [0, 32] {
        pane.reader().latest().complete_ok(vec![]);
        pane.poll(at_secs(start + 1));
        pane.reader().latest().complete_ok(vec![]);
        pane.watcher().latest().push_signal(Signal::Lost);
        pane.poll(at_secs(start + 2));
        assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
        if start == 0 {
            assert_eq!(pane.next_deadline(), Some(at_secs(32)));
            pane.tick(at_secs(32));
        }
    }
    assert_eq!(pane.next_deadline(), None);
    for at in [64, 96, 128] {
        pane.poll(at_secs(at));
    }
    assert_eq!(pane.reader().start_count(), 4);
    assert_eq!(pane.watcher().start_count(), 2);

    // Manual recovery with an actually stable native watch earns another
    // one-shot attempt, even if the pane is idle the entire time.
    pane.recover_remote(at_secs(130));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_secs(131));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_secs(132));
    assert_eq!(pane.next_deadline(), None);
    pane.watcher().latest().push_signal(Signal::Lost);
    pane.poll(at_secs(162));
    assert_eq!(pane.next_deadline(), Some(at_secs(192)));
}

#[test]
fn cancel_back_to_ready_preserves_recovery_budget_at_navigation_time() {
    for (away, earned) in [(63, false), (64, true)] {
        let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
        pane.navigate(unc_folder("nas", "music", &[]), at_secs(0));
        pane.reader().latest().complete_ok(vec![]);
        pane.poll(at_secs(1));
        pane.watcher().latest().push_signal(Signal::Lost);
        pane.poll(at_secs(2));
        pane.tick(at_secs(32));
        pane.reader().latest().complete_ok(vec![]);
        pane.poll(at_secs(33));
        pane.reader().latest().complete_ok(vec![]);
        pane.poll(at_secs(34));
        assert!(matches!(pane.phase(), PanePhase::Ready { .. }));

        // Time away, including superseding the first pending navigation,
        // cannot contribute to the old registration's stability window.
        pane.navigate(local_folder(&["first"]), at_secs(away));
        pane.navigate(local_folder(&["second"]), at_secs(65));
        pane.cancel(at_secs(66));
        pane.poll(at_secs(67));
        pane.watcher().latest().push_signal(Signal::Lost);
        pane.poll(at_secs(68));
        assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
        assert_eq!(pane.next_deadline(), earned.then(|| at_secs(98)));
        let before = pane.reader().start_count();
        pane.tick(at_secs(98));
        assert_eq!(pane.reader().start_count(), before + usize::from(earned));
    }
}

#[test]
fn cancel_restores_original_reconnect_deadline_and_spent_attempt() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let share = unc_folder("nas", "music", &[]);
    let other = local_folder(&["other"]);
    pane.navigate(share.clone(), at_secs(0));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_ms(1));
    pane.watcher().latest().push_signal(Signal::Lost);
    pane.poll(at_secs(1));
    let due = at_secs(31);
    assert_eq!(pane.next_deadline(), Some(due));

    pane.navigate(other.clone(), at_secs(10));
    pane.tick(at_secs(12));
    assert_eq!(pane.cancel(at_secs(13)).next_deadline, Some(due));
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: share,
            since: at_secs(1),
        }
    );
    let before = pane.reader().start_count();
    pane.tick(at_ms(30_999));
    assert_eq!(pane.reader().start_count(), before);
    pane.tick(due);
    pane.tick(due);
    assert_eq!(pane.reader().start_count(), before + 1);
    pane.reader()
        .latest()
        .complete_err(io::ErrorKind::TimedOut.into());
    pane.poll(at_secs(32));

    pane.navigate(other, at_secs(34));
    assert_eq!(pane.cancel(at_secs(35)).next_deadline, None);
    pane.tick(at_secs(80));
    assert_eq!(pane.reader().start_count(), before + 2);
    // A manual reconnect whose watch fails before activation must not
    // regenerate the spent automatic attempt.
    pane.recover_remote(at_secs(81));
    pane.watcher_mut()
        .fail_next_start
        .push_back(io::ErrorKind::HostUnreachable.into());
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_secs(82));
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    assert_eq!(pane.next_deadline(), None);
    pane.tick(at_secs(120));
    assert_eq!(pane.reader().start_count(), before + 3);
}

#[test]
fn review_reconnect_is_one_shot_and_focus_respects_shared_quarantine() {
    let cache = crate::net::ReachabilityCache::unc_only();
    let dir = unc_folder("nas", "music", &[]);
    let mut pane = PaneListing::with_reachability(FakeReader::new(), FakeWatcher::new(), cache);
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "old", Kind::File)]);
    pane.poll(at_ms(1));
    pane.reader()
        .latest()
        .push_error(io::ErrorKind::HostUnreachable.into());
    pane.poll(at_secs(1));
    assert_eq!(pane.next_deadline(), Some(at_secs(31)));
    pane.recover_remote(at_secs(4));
    pane.refresh_visible(at_secs(5));
    assert_eq!(pane.reader().start_count(), 2);
    pane.tick(at_secs(31));
    assert_eq!(pane.reader().start_count(), 3);
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));
    assert_eq!(visible_names(&pane), ["old"]);
    pane.reader()
        .latest()
        .complete_err(io::ErrorKind::TimedOut.into());
    pane.poll(at_secs(32));
    assert_eq!(pane.next_deadline(), None);
    pane.tick(at_secs(80));
    assert_eq!(pane.reader().start_count(), 3);
    pane.recover_remote(at_secs(81));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "new", Kind::File)]);
    pane.poll(at_secs(82));
    assert!(pane.is_watching());
    assert_eq!(visible_names(&pane), ["new"]);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "updated", Kind::File)]);
    pane.poll(at_secs(83));
    assert_eq!(visible_names(&pane), ["updated"]);
    assert_eq!(pane.next_deadline(), None);
    assert_eq!(pane.reader().start_count(), 5);
}

#[test]
fn review_renewal_retries_are_bounded_while_old_watch_still_delivers() {
    let dir = local_folder(&["renew"]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(at_ms(1));
    let old = pane.watcher().latest();
    for _ in 0..MAX_WATCH_START_ATTEMPTS {
        pane.watcher_mut()
            .fail_next_start
            .push_back(io::Error::other("backend unavailable"));
    }
    let mut now = at_secs(31);
    pane.tick(now);
    pane.reader().latest().complete_ok(vec![]);
    pane.poll(now);
    for _ in 1..MAX_WATCH_START_ATTEMPTS {
        now += WATCH_RETRY_DELAY;
        pane.poll(now);
    }
    assert!(matches!(
        pane.watch_status(),
        WatchStatus::Failed {
            next_retry_at: None,
            ..
        }
    ));
    assert!(!old.is_dropped());
    old.push_signal(Signal::Rescan);
    pane.poll(now);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "new", Kind::File)]);
    pane.poll(now);
    assert_eq!(visible_names(&pane), ["new"]);
    pane.tick(at_secs(62));
    assert_eq!(pane.watcher().start_count(), 1);
}

#[test]
fn review_remote_watch_activation_closes_registration_gap_once() {
    let dir = unc_folder("nas", "media", &[]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::manual());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "before", Kind::File)]);
    pane.poll(at_ms(1));
    // Mutation before registration: no native notification will arrive.
    pane.watcher().latest().finish_ok();
    pane.poll(at_secs(1));
    assert_eq!(pane.reader().start_count(), 2);
    assert_eq!(visible_names(&pane), ["before"]);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "after", Kind::File)]);
    pane.poll(at_secs(2));
    assert_eq!(visible_names(&pane), ["after"]);
    pane.tick(at_secs(100));
    assert_eq!(pane.next_deadline(), None);
    assert_eq!(pane.watcher().start_count(), 1);
    assert_eq!(pane.reader().start_count(), 2);
}

#[test]
fn local_watcher_coalesces_invalidations_and_reloads_on_loss() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let dir = local_folder(&["Work"]);

    pane.navigate(dir.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "a.txt", Kind::File)]);
    pane.poll(at_ms(5));

    let watch = pane.watcher().latest();
    assert_eq!(pane.next_deadline(), Some(at_ms(30_005)));
    assert!(watch.options.remote_key.is_none());
    watch.push_signal(Signal::Changed(Change::Created(make_entry(
        &dir,
        "b.txt",
        Kind::File,
    ))));
    pane.poll(at_ms(20));
    let scan = pane.reader().latest();
    scan.push_batch(vec![make_entry(&dir, "b.txt", Kind::File)]);
    watch.push_signal(Signal::Rescan);
    watch.push_signal(Signal::Rescan);
    pane.poll(at_ms(40));
    assert_eq!(pane.reader().start_count(), 2);
    assert_eq!(visible_names(&pane), vec!["a.txt"]);
    assert!(!watch.is_dropped());
    scan.complete_ok(vec![make_entry(&dir, "b.txt", Kind::File)]);
    pane.poll(at_ms(50));
    assert_eq!(pane.reader().start_count(), 3);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dir, "d.txt", Kind::File)]);
    pane.poll(at_ms(70));
    assert_eq!(visible_names(&pane), vec!["d.txt"]);
    // Renewal is measured from registration, independent of scan completions.
    assert_eq!(pane.next_deadline(), Some(at_ms(30_005)));

    // Local watcher Lost triggers a reload; if folder was deleted, transitions to Failed.
    let watch2 = pane.watcher().latest();
    watch2.push_signal(Signal::Lost);
    pane.poll(at_ms(90));
    assert!(pane.phase().is_loading());
    pane.reader()
        .latest()
        .complete_err(io::Error::new(io::ErrorKind::NotFound, "folder removed"));
    pane.poll(at_ms(95));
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

    pane.navigate(share.clone(), at_ms(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&share, "img1.jpg", Kind::File)]);
    pane.poll(at_ms(20));

    let watch = pane.watcher().latest();
    assert!(pane.reconcile_at.is_none());
    assert_eq!(watch.options.remote_key.as_deref(), Some("unc:nas"));

    // Network share drops: keeps last listing, dimmed & dated in Disconnected.
    let drop_time = at_secs(5);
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
    assert_eq!(pane.scanned_at(), Some(at_ms(20)));

    // Retry reconnects and returns to Ready.
    let retry_time = at_secs(7);
    pane.retry(retry_time);
    pane.reader().latest().complete_ok(vec![
        make_entry(&share, "img1.jpg", Kind::File),
        make_entry(&share, "img2.jpg", Kind::File),
    ]);
    pane.poll(retry_time + Duration::from_millis(30));
    assert_eq!(pane.phase(), &PanePhase::Ready { location: share });
    assert_eq!(visible_names(&pane), vec!["img1.jpg", "img2.jpg"]);
    assert_eq!(
        pane.scanned_at(),
        Some(retry_time + Duration::from_millis(30))
    );
}

#[test]
fn reachability_seam_records_timeout_and_short_circuits_retry() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::new(),
        FakeReachability::default(),
    );
    let dead = unc_folder("offline", "share", &[]);

    pane.navigate(dead.clone(), at_secs(0));
    assert_eq!(pane.reader().start_count(), 1);

    // Timeout at 15 s records the host as unreachable.
    pane.tick(at_secs(15));
    assert_eq!(pane.reachability().timeout_calls, 1);

    // Retry within 30 s fails immediately via reachability seam without starting a read.
    pane.retry(at_secs(16));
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
    pane.retry(at_secs(46));
    assert_eq!(pane.reader().start_count(), 2);
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&dead, "ok.txt", Kind::File)]);
    pane.poll(at_ms(46_010));
    assert_eq!(pane.reachability().reachable_calls, 1);
    assert_eq!(pane.phase(), &PanePhase::Ready { location: dead });
}

#[test]
fn hidden_stream_and_refresh_release_reads_without_quarantine() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::new(),
        FakeReachability::default(),
    );
    let share = unc_folder("nas", "huge", &[]);
    pane.navigate(share.clone(), at_secs(0));
    let stream = pane.reader().latest();
    stream.push_batch(vec![make_entry(&share, "part", Kind::File)]);
    pane.poll(at_ms(5));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));
    assert!(pane.suspend_reads(at_ms(10)));
    assert!(stream.is_cancelled());
    assert!(pane.active_read_id().is_none());
    pane.poll(at_secs(30));
    assert_eq!(pane.reachability().timeout_calls, 0);
    pane.navigate(share.clone(), at_secs(30));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&share, "all", Kind::File)]);
    pane.poll(at_ms(30_010));
    pane.refresh_visible(at_ms(30_020));
    let refresh = pane.reader().latest();
    assert!(!pane.suspend_reads(at_ms(30_030)));
    assert!(refresh.is_cancelled());
    assert!(pane.active_read_id().is_none());
    assert_eq!(pane.row_count(), 1);
    pane.poll(at_secs(60));
    assert!(pane.active_read_id().is_some());
    assert_eq!(pane.reachability().timeout_calls, 0);
}

#[test]
fn streaming_stalled_past_timeout_is_abandoned() {
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    let share = unc_folder("nas", "huge", &[]);

    pane.navigate(share.clone(), at_secs(0));
    let read = pane.reader().latest();
    read.push_batch(vec![make_entry(&share, "part1.bin", Kind::File)]);
    pane.poll(at_ms(50));
    assert!(matches!(pane.phase(), PanePhase::Streaming { .. }));

    // Stalls without Complete until 15 s.
    let u = pane.tick(at_secs(15));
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

// --- Final re-review regression tests ---------------------------------------

#[derive(Debug)]
struct NotifyLikeWrapper(io::Error);

impl std::fmt::Display for NotifyLikeWrapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "notify error: {}", self.0)
    }
}

impl std::error::Error for NotifyLikeWrapper {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[test]
fn final_rereview1_wrapped_dirwatch_errors_disconnect_remote_and_record_timeout() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::manual(),
        FakeReachability::default(),
    );
    let nas = unc_folder("nas", "media", &[]);

    // Toolkit's dirwatch wraps errors with io::Error::other (outer ErrorKind::Other).
    pane.navigate(nas.clone(), at_secs(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas, "track.flac", Kind::File)]);
    pane.poll(at_ms(20));

    let wrapped_kind = io::Error::other(NotifyLikeWrapper(io::Error::new(
        io::ErrorKind::NetworkUnreachable,
        "unreachable via notify",
    )));
    assert_eq!(wrapped_kind.kind(), io::ErrorKind::Other);
    pane.watcher().latest().finish_err(wrapped_kind);
    pane.poll(at_ms(50));

    assert_eq!(pane.reachability().timeout_calls, 1);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: nas,
            since: at_ms(50),
        }
    );
    assert_eq!(pane.watch_status(), &WatchStatus::Inactive);
}

#[cfg(windows)]
#[test]
fn final_rereview1_windows_wrapped_raw_os_network_codes_classify_watches_and_reads() {
    // 1. Exact toolkit pattern: io::Error::other wrapping io::Error::from_raw_os_error(64)
    //    (ERROR_NETNAME_DELETED) on watcher registration -> Disconnected + record_timeout.
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::manual(),
        FakeReachability::default(),
    );
    let nas = unc_folder("nas", "vanished", &[]);
    pane.navigate(nas.clone(), at_secs(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas, "file.bin", Kind::File)]);
    pane.poll(at_ms(10));

    let err_64 = io::Error::other(io::Error::from_raw_os_error(64));
    assert_eq!(err_64.kind(), io::ErrorKind::Other);
    pane.watcher().latest().finish_err(err_64);
    pane.poll(at_ms(25));

    assert_eq!(pane.reachability().timeout_calls, 1);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: nas,
            since: at_ms(25),
        }
    );
    assert_eq!(pane.watch_status(), &WatchStatus::Inactive);

    // 2. Double-wrapped notify-style error (io::Error::other(NotifyLikeWrapper(raw 53)))
    //    also disconnects immediately on a remote share.
    let nas2 = unc_folder("nas2", "vanished", &[]);
    pane.navigate(nas2.clone(), at_secs(40));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas2, "other.bin", Kind::File)]);
    pane.poll(at_ms(40_010));
    pane.watcher()
        .latest()
        .finish_err(io::Error::other(NotifyLikeWrapper(
            io::Error::from_raw_os_error(53), // ERROR_BAD_NETPATH
        )));
    pane.poll(at_ms(40_020));
    assert_eq!(pane.reachability().timeout_calls, 2);
    assert!(matches!(pane.phase(), PanePhase::Disconnected { .. }));

    // 3. Same classifier applies to folder reads for Windows network and timeout codes.
    let network_codes = [
        (53, ListingErrorKind::Unreachable),    // ERROR_BAD_NETPATH
        (59, ListingErrorKind::Unreachable),    // ERROR_UNEXP_NET_ERR
        (64, ListingErrorKind::Unreachable),    // ERROR_NETNAME_DELETED
        (67, ListingErrorKind::Unreachable),    // ERROR_BAD_NET_NAME
        (121, ListingErrorKind::TimedOut),      // ERROR_SEM_TIMEOUT
        (1231, ListingErrorKind::Unreachable),  // ERROR_NETWORK_UNREACHABLE
        (1232, ListingErrorKind::Unreachable),  // ERROR_HOST_UNREACHABLE
        (1236, ListingErrorKind::Unreachable),  // ERROR_CONNECTION_ABORTED
        (10054, ListingErrorKind::Unreachable), // WSAECONNRESET
        (10060, ListingErrorKind::TimedOut),    // WSAETIMEDOUT
    ];
    for (idx, (code, expected_kind)) in network_codes.into_iter().enumerate() {
        let mut read_pane = PaneListing::with_reachability(
            FakeReader::new(),
            FakeWatcher::new(),
            FakeReachability::default(),
        );
        let target = unc_folder(&format!("srv{idx}"), "share", &[]);
        read_pane.navigate(target, at_secs(idx as u64));
        read_pane
            .reader()
            .latest()
            .complete_err(io::Error::other(io::Error::from_raw_os_error(code)));
        read_pane.poll(at_secs(idx as u64) + Duration::from_millis(10));

        assert_eq!(
            read_pane.reachability().timeout_calls,
            1,
            "code {code} must record_timeout"
        );
        match read_pane.phase() {
            PanePhase::Failed(err) => {
                assert_eq!(err.kind, expected_kind, "wrong kind for code {code}");
                assert!(err.offer_network_settings);
            }
            other => panic!("code {code}: expected Failed, got {other:?}"),
        }
    }
}

/// Shared fake watcher mimicking cloned `RealFolderWatcher` across two panes.
#[derive(Default)]
struct SharedFakeWatcherState {
    inflight_by_server: HashMap<String, usize>,
    started: Vec<(FolderPath, FakeWatchController)>,
    fail_next_start: VecDeque<io::Error>,
}

#[derive(Clone, Default)]
struct SharedFakeWatcher {
    inner: Rc<RefCell<SharedFakeWatcherState>>,
}

impl SharedFakeWatcher {
    fn latest(&self) -> FakeWatchController {
        self.inner
            .borrow()
            .started
            .last()
            .expect("watch started")
            .1
            .clone()
    }

    fn start_count(&self) -> usize {
        self.inner.borrow().started.len()
    }

    fn finish_ok(&self, controller: &FakeWatchController) {
        controller.finish_ok();
        if let Some(key) = &controller.options.remote_key {
            let mut st = self.inner.borrow_mut();
            if let Some(count) = st.inflight_by_server.get_mut(key) {
                if *count <= 1 {
                    st.inflight_by_server.remove(key);
                } else {
                    *count -= 1;
                }
            }
        }
    }

    fn push_fail(&self, err: io::Error) {
        self.inner.borrow_mut().fail_next_start.push_back(err);
    }
}

impl FolderWatcher for SharedFakeWatcher {
    type Watch = FakeWatchHandle;
    type Pending = FakePendingWatch;

    fn start_watch(
        &mut self,
        path: &FolderPath,
        options: WatchOptions,
    ) -> io::Result<WatchInit<Self::Pending>> {
        let mut st = self.inner.borrow_mut();
        if let Some(key) = &options.remote_key {
            let count = st.inflight_by_server.get(key).copied().unwrap_or(0);
            if count >= MAX_PENDING_WATCHES_PER_SERVER {
                return Ok(WatchInit::ServerBusy);
            }
        }
        if let Some(err) = st.fail_next_start.pop_front() {
            return Err(err);
        }
        if let Some(key) = &options.remote_key {
            *st.inflight_by_server.entry(key.clone()).or_insert(0) += 1;
        }
        let watch = Rc::new(RefCell::new(FakeWatchState::default()));
        let pending = Rc::new(RefCell::new(FakePendingState::new(true)));
        let controller = FakeWatchController {
            options,
            pending: Rc::clone(&pending),
            watch,
        };
        st.started.push((path.clone(), controller));
        Ok(WatchInit::Started(FakePendingWatch { state: pending }))
    }
}

#[test]
fn final_rereview2_shared_watcher_slot_contention_defers_without_burning_retry_budget() {
    let shared_watcher = SharedFakeWatcher::default();
    let mut pane_a = PaneListing::new(FakeReader::new(), shared_watcher.clone());
    let mut pane_b = PaneListing::new(FakeReader::new(), shared_watcher.clone());

    let share_a = unc_folder("nas", "shareA", &[]);
    let share_b = unc_folder("nas", "shareB", &[]);

    // At t = 0: Pane A completes and starts a slow 12 s watch registration on "unc:nas".
    pane_a.navigate(share_a.clone(), at_secs(0));
    pane_a
        .reader()
        .latest()
        .complete_ok(vec![make_entry(&share_a, "a.txt", Kind::File)]);
    pane_a.poll(at_secs(0));
    assert_eq!(
        pane_a.watch_status(),
        &WatchStatus::Pending {
            attempt: 1,
            started_at: at_secs(0),
        }
    );
    let watch_a = shared_watcher.latest();
    assert_eq!(shared_watcher.start_count(), 1);

    // At t = 0: Pane B completes on the same server -> deferred in WaitingForSlot (0 attempts used).
    pane_b.navigate(share_b.clone(), at_secs(0));
    pane_b
        .reader()
        .latest()
        .complete_ok(vec![make_entry(&share_b, "b.txt", Kind::File)]);
    pane_b.poll(at_secs(0));
    assert_eq!(shared_watcher.start_count(), 1);
    assert_eq!(
        pane_b.watch_status(),
        &WatchStatus::WaitingForSlot {
            next_attempt: 1,
            next_check_at: at_secs(0) + WATCH_SLOT_POLL_DELAY,
        }
    );

    // At t = 1..=11 s (including 5 s and 10 s): slot stays busy -> Pane B keeps deferring
    // without exhausting its 3-attempt budget!
    for sec in 1..=11 {
        pane_b.tick(at_secs(sec));
        assert_eq!(shared_watcher.start_count(), 1);
        assert!(
            matches!(
                pane_b.watch_status(),
                WatchStatus::WaitingForSlot {
                    next_attempt: 1,
                    ..
                }
            ),
            "at t={sec}s Pane B must stay WaitingForSlot with next_attempt=1, got {:?}",
            pane_b.watch_status()
        );
    }

    // At t = 12 s: Pane A's registration finishes and frees the "unc:nas" slot.
    shared_watcher.finish_ok(&watch_a);
    pane_a.poll(at_secs(12));
    assert_eq!(pane_a.watch_status(), &WatchStatus::Active);

    // Pane B immediately acquires the freed slot on poll(12 s) with attempt 1!
    let u = pane_b.poll(at_secs(12));
    assert!(u.changed);
    assert_eq!(shared_watcher.start_count(), 2);
    assert_eq!(
        pane_b.watch_status(),
        &WatchStatus::Pending {
            attempt: 1,
            started_at: at_secs(12),
        }
    );
    let watch_b = shared_watcher.latest();
    shared_watcher.finish_ok(&watch_b);
    pane_b.poll(at_ms(12_050));
    assert_eq!(pane_b.watch_status(), &WatchStatus::Active);

    // Verify real start failures STILL count against MAX_WATCH_START_ATTEMPTS.
    let share_c = unc_folder("nas", "shareC", &[]);
    shared_watcher.push_fail(io::Error::new(io::ErrorKind::PermissionDenied, "denied 1"));
    shared_watcher.push_fail(io::Error::new(io::ErrorKind::PermissionDenied, "denied 2"));
    shared_watcher.push_fail(io::Error::new(io::ErrorKind::PermissionDenied, "denied 3"));

    let mut pane_c = PaneListing::new(FakeReader::new(), shared_watcher.clone());
    pane_c.navigate(share_c.clone(), at_secs(20));
    pane_c
        .reader()
        .latest()
        .complete_ok(vec![make_entry(&share_c, "c.txt", Kind::File)]);
    pane_c.poll(at_secs(20));
    assert!(matches!(
        pane_c.watch_status(),
        WatchStatus::Failed {
            attempts: 1,
            next_retry_at: Some(_),
            ..
        }
    ));
    pane_c.poll(at_secs(25));
    assert!(matches!(
        pane_c.watch_status(),
        WatchStatus::Failed {
            attempts: 2,
            next_retry_at: Some(_),
            ..
        }
    ));
    pane_c.poll(at_secs(30));
    assert!(matches!(
        pane_c.watch_status(),
        WatchStatus::Failed {
            attempts: MAX_WATCH_START_ATTEMPTS,
            next_retry_at: None,
            ..
        }
    ));
}

#[test]
fn real_notify_error_wrapped_in_io_other_disconnects_remote_and_keeps_local_ready() {
    let mut pane = PaneListing::with_reachability(
        FakeReader::new(),
        FakeWatcher::manual(),
        FakeReachability::default(),
    );

    // Exact production chain from mdshared-app dirwatch.rs:810-814:
    // io::Error::other(notify::Error::io(...)) where notify 9.0.0 does not implement Error::source().
    let nas = unc_folder("nas", "dropped", &[]);
    pane.navigate(nas.clone(), at_secs(0));
    pane.reader()
        .latest()
        .complete_ok(vec![make_entry(&nas, "clip.mkv", Kind::File)]);
    pane.poll(at_ms(10));

    let notify_err = io::Error::other(notify::Error::io(io::Error::new(
        io::ErrorKind::NetworkUnreachable,
        "network unreachable",
    )));
    assert_eq!(notify_err.kind(), io::ErrorKind::Other);
    pane.watcher().latest().finish_err(notify_err);
    pane.poll(at_ms(25));
    assert_eq!(pane.reachability().timeout_calls, 1);
    assert_eq!(
        pane.phase(),
        &PanePhase::Disconnected {
            location: nas,
            since: at_ms(25),
        }
    );

    #[cfg(windows)]
    {
        // Exact Windows production chain: io::Error::other(notify::Error::io(from_raw_os_error(64)))
        // (ERROR_NETNAME_DELETED) -> Disconnected for remote share.
        let nas2 = unc_folder("nas2", "dropped", &[]);
        pane.navigate(nas2.clone(), at_secs(40));
        pane.reader()
            .latest()
            .complete_ok(vec![make_entry(&nas2, "report.pdf", Kind::File)]);
        pane.poll(at_ms(40_010));

        let win64 = io::Error::other(notify::Error::io(io::Error::from_raw_os_error(64)));
        assert_eq!(win64.kind(), io::ErrorKind::Other);
        pane.watcher().latest().finish_err(win64);
        pane.poll(at_ms(40_025));
        assert_eq!(pane.reachability().timeout_calls, 2);
        assert_eq!(
            pane.phase(),
            &PanePhase::Disconnected {
                location: nas2,
                since: at_ms(40_025),
            }
        );
        assert_eq!(pane.watch_status(), &WatchStatus::Inactive);
        assert_eq!(visible_names(&pane), vec!["report.pdf"]);

        // Same error on a local folder stays Ready with WatchStatus::Failed (never Disconnected).
        let local = local_folder(&["Local"]);
        pane.navigate(local.clone(), at_secs(80));
        pane.reader()
            .latest()
            .complete_ok(vec![make_entry(&local, "notes.txt", Kind::File)]);
        pane.poll(at_ms(80_010));

        let local_err = io::Error::other(notify::Error::io(io::Error::from_raw_os_error(64)));
        pane.watcher().latest().finish_err(local_err);
        pane.poll(at_ms(80_025));
        assert_eq!(pane.reachability().timeout_calls, 2);
        assert_eq!(pane.phase(), &PanePhase::Ready { location: local });
        assert!(matches!(
            pane.watch_status(),
            WatchStatus::Failed { attempts: 1, .. }
        ));
    }
}

#[test]
fn scan_changes_with_every_read_but_not_with_a_view_or_a_failed_refresh() {
    let dir = local_folder(&["photos"]);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    assert_eq!(pane.scan(), None);
    let before = std::time::SystemTime::now();
    pane.navigate(dir.clone(), at_ms(5));
    let admitted = std::time::SystemTime::now();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(pane.scan(), None);
    let rows = || vec![make_entry(&dir, "a.png", Kind::File)];
    pane.reader().latest().complete_ok(rows());
    pane.poll(at_ms(90));
    // The start of the read, not its completion.
    let first = pane.scan().unwrap();
    assert_eq!(first.started, at_ms(5));
    assert!((before..=admitted).contains(&first.wall));

    pane.set_filter("a", at_ms(100));
    pane.poll(at_ms(110));
    assert_eq!(pane.scan(), Some(first));

    // Identical rows still count: the file behind them may be another one.
    pane.refresh_visible(at_ms(200));
    assert_eq!(pane.scan(), Some(first));
    pane.reader().latest().complete_ok(rows());
    pane.poll(at_ms(210));
    let second = pane.scan().unwrap();
    assert!(second.serial > first.serial);
    assert_eq!(second.started, at_ms(200));

    // Escape returns to the old rows and to the read they came from.
    pane.navigate(local_folder(&["other"]), at_ms(300));
    pane.poll(at_ms(500));
    assert_eq!(pane.scan(), None);
    pane.cancel(at_ms(510));
    assert_eq!(pane.scan(), Some(second));
}

#[test]
fn watch_names_are_kept_until_taken_and_uncertain_reports_cover_everything() {
    let dir = local_folder(&["photos"]);
    let entry = |name: &str| make_entry(&dir, name, Kind::File);
    let mut pane = PaneListing::new(FakeReader::new(), FakeWatcher::new());
    pane.navigate(dir.clone(), at_ms(0));
    pane.reader().latest().complete_ok(vec![entry("a.png")]);
    pane.poll(at_ms(1));
    let watch = pane.watcher().latest();
    let mut report = |signals: Vec<Signal>| {
        for signal in signals {
            watch.push_signal(signal);
        }
        pane.poll(at_ms(2));
        let touched = pane.take_touched();
        assert_eq!(pane.take_touched(), Touched::default());
        touched
    };
    let changed = |change| Signal::Changed(change);
    let path = |name: &str| entry(name).path;
    assert_eq!(
        report(vec![
            changed(Change::Modified(entry("a.png"))),
            changed(Change::Modified(entry("a.png"))),
            changed(Change::Removed(path("b.png"))),
            changed(Change::Renamed {
                from: path("c.png"),
                to: entry("d.png"),
            }),
        ]),
        Touched {
            all: false,
            paths: ["a.png", "b.png", "c.png", "d.png"].map(path).to_vec(),
        }
    );
    let everything = Touched {
        all: true,
        paths: vec![],
    };
    assert_eq!(report(vec![Signal::Rescan]), everything);
    // Office and editor temporaries are not short names.
    let temporaries = [
        "~$report.docx",
        "~WRL0003.tmp",
        "notes~",
        "notes.md~",
        "~1.png",
        "holiday~2024.png",
        "a~1.jpeg",
        "a~1.b.png",
        "a~b1.png",
    ];
    for name in temporaries {
        let reported = report(vec![changed(Change::Removed(path(name)))]);
        assert_eq!(reported.paths, [path(name)], "{name}");
        assert!(!reported.all);
    }
    for name in ["PHOTOS~1", "A~12.JPG", "ÖDEV~1.PNG", "photo~10.pn"] {
        let reported = report(vec![changed(Change::Removed(path(name)))]);
        assert_eq!(reported, everything, "{name}");
    }
    // A short name cannot be matched to its row.
    assert_eq!(
        report(vec![
            changed(Change::Modified(entry("a.png"))),
            changed(Change::Removed(path("PHOTOS~1.PNG"))),
            changed(Change::Modified(entry("b.png"))),
        ]),
        everything
    );
    let many = (0..65).map(|i| changed(Change::Removed(path(&format!("{i}.png")))));
    assert_eq!(report(many.collect()), everything);

    // Names from the previous folder never reach the next one.
    watch.push_signal(changed(Change::Modified(entry("a.png"))));
    pane.poll(at_ms(3));
    pane.navigate(local_folder(&["other"]), at_ms(4));
    assert_eq!(pane.take_touched(), Touched::default());
}
