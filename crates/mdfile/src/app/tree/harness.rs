//! Deterministic headless test harness for [`super::TreeRuntime`].
//!
//! Provides:
//! - A deterministic fake clock (`at_ms` / `at_secs`) with zero sleeps.
//! - [`PreparedTreeFixture`]: creates a tiny temporary directory once and runs
//!   `CompactRead` once per fixture folder to build genuine
//!   `Snapshot::Prepared(CompactListing)` values with real `directory()`
//!   bindings and real `prepare_view()` support.
//! - [`SyntheticSource`]: an in-memory [`ListingSource`] for testing attributes
//!   and native filenames that cannot/should not be created on a real NTFS
//!   volume (offline, placeholder, reparse points, unpaired UTF-16 surrogates,
//!   Windows reserved DOS device names, trailing dots/spaces).
//! - [`FakeBranchFactory`]: injectable [`BranchFactory`] backed by deterministic
//!   fake readers, fake watchers, fake reachability, and an explicit wake queue.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use mdfile_core::listing::{
    CompactEntry, CompactView, FolderReader, FolderWatcher, Generation, PaneListing, PendingWatch,
    Reachability, ReadHandle, ReaderEvent, ReaderId, Snapshot, WatchHandle, WatchInit,
    WatchOptions, WatchStart,
};
use mdfile_core::location::{FolderPath, Location, PathRoot};
use mdfile_core::treelist::ListingSource;
use mdshared_app::dirlist::{
    Attributes, BatchOptions, CompactEvent, CompactListing, CompactRead, Kind, ReparseKind,
    StreamHooks, ViewJob,
};
use mdshared_app::dirwatch::Signal;

use super::{BranchFactory, BranchWake, RootPhase, RootSnapshot};

static CLOCK_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

pub(super) fn at_ms(ms: u64) -> Instant {
    *CLOCK_EPOCH + Duration::from_millis(ms)
}

pub(super) fn at_secs(secs: u64) -> Instant {
    *CLOCK_EPOCH + Duration::from_secs(secs)
}

// --- Temp fixture for real Snapshot::Prepared(CompactListing) ----------------

static FIXTURE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) struct PreparedTreeFixture {
    root_dir: PathBuf,
    root_folder: FolderPath,
}

impl PreparedTreeFixture {
    pub(super) fn new(label: &str) -> Self {
        let id = FIXTURE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root_dir = std::env::temp_dir().join(format!(
            "mdfile-tree-rt-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root_dir);
        std::fs::create_dir_all(&root_dir).expect("create fixture root");
        let root_folder =
            crate::navigation::start_folder(&root_dir).expect("convert fixture root to FolderPath");
        Self {
            root_dir,
            root_folder,
        }
    }

    pub(super) fn root_folder(&self) -> &FolderPath {
        &self.root_folder
    }

    pub(super) fn root_path(&self) -> &Path {
        &self.root_dir
    }

    pub(super) fn folder(&self, rel: &[&str]) -> FolderPath {
        let mut out = self.root_folder.clone();
        for seg in rel {
            out = out.join_segment(*seg);
        }
        out
    }

    pub(super) fn path(&self, rel: &[&str]) -> PathBuf {
        self.folder(rel).to_path_buf()
    }

    pub(super) fn create_dir(&self, rel: &[&str]) -> PathBuf {
        let path = self.path(rel);
        std::fs::create_dir_all(&path).expect("create fixture dir");
        path
    }

    pub(super) fn create_file(&self, rel: &[&str], bytes: &[u8]) -> PathBuf {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&path, bytes).expect("write fixture file");
        path
    }

    pub(super) fn remove_dir_all(&self, rel: &[&str]) {
        let path = self.path(rel);
        let _ = std::fs::remove_dir_all(&path);
    }

    pub(super) fn remove_file(&self, rel: &[&str]) {
        let path = self.path(rel);
        let _ = std::fs::remove_file(&path);
    }

    /// Reads one fixture directory into a genuine `Snapshot::Prepared(CompactListing)`.
    pub(super) fn snapshot(&self, rel: &[&str], view: CompactView) -> Snapshot {
        let dir = self.path(rel);
        Snapshot::Prepared(read_compact_listing(&dir, view))
    }
}

impl Drop for PreparedTreeFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root_dir);
    }
}

pub(super) fn read_compact_listing(dir: &Path, view: CompactView) -> CompactListing {
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut read = CompactRead::start(
        dir.to_path_buf(),
        view,
        BatchOptions::new(),
        move || {
            let _ = tx.try_send(());
        },
        StreamHooks::new(),
    )
    .expect("start CompactRead");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for event in read.take_events() {
            if let CompactEvent::Complete(_, result) = event {
                return result.expect("CompactRead complete");
            }
        }
        let now = Instant::now();
        assert!(now < deadline, "CompactRead timed out for {dir:?}");
        let _ = rx.recv_timeout(deadline.saturating_duration_since(now));
    }
}

// --- Synthetic ListingSource for edge-case attributes & native names ---------

#[derive(Clone, Debug)]
pub(super) struct SyntheticEntry {
    pub(super) name: OsString,
    pub(super) kind: Kind,
    pub(super) attributes: Attributes,
}

impl SyntheticEntry {
    pub(super) fn folder(name: impl Into<OsString>) -> Self {
        Self {
            name: name.into(),
            kind: Kind::Folder,
            attributes: Attributes {
                hidden: false,
                system: false,
                read_only: false,
                offline: false,
                placeholder: false,
                reparse: ReparseKind::None,
            },
        }
    }

    pub(super) fn file(name: impl Into<OsString>) -> Self {
        Self {
            name: name.into(),
            kind: Kind::File,
            attributes: Attributes {
                hidden: false,
                system: false,
                read_only: false,
                offline: false,
                placeholder: false,
                reparse: ReparseKind::None,
            },
        }
    }

    pub(super) fn offline(mut self) -> Self {
        self.attributes.offline = true;
        self
    }

    pub(super) fn placeholder(mut self) -> Self {
        self.attributes.placeholder = true;
        self
    }

    pub(super) fn reparse(mut self, reparse: ReparseKind) -> Self {
        self.attributes.reparse = reparse;
        self
    }
}

pub(super) struct SyntheticSource {
    dir: PathBuf,
    entries: Vec<SyntheticEntry>,
}

impl SyntheticSource {
    pub(super) fn new(dir: PathBuf, entries: Vec<SyntheticEntry>) -> Self {
        Self { dir, entries }
    }
}

impl ListingSource for SyntheticSource {
    fn row_count(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        let e = self.entries.get(row)?;
        Some(CompactEntry {
            name: e.name.as_os_str(),
            kind: e.kind,
            size: 0,
            modified: None,
            created: None,
            attributes: e.attributes,
        })
    }

    fn row_of(&self, path: &Path) -> Option<usize> {
        if path.parent() != Some(self.dir.as_path()) {
            return None;
        }
        let target_name: &OsStr = path.file_name()?;
        self.entries
            .iter()
            .position(|e| e.name.as_os_str() == target_name)
    }

    fn directory(&self) -> Option<&Path> {
        Some(&self.dir)
    }
}

// --- Deterministic Fake Reader / Watcher / Reachability / Factory ------------

#[derive(Default)]
struct FakeReadInner {
    events: VecDeque<ReaderEvent>,
    cancelled: bool,
    finished: bool,
}

#[derive(Clone)]
pub(super) struct FakeReadControl {
    pub(super) id: ReaderId,
    pub(super) wake: BranchWake,
    pub(super) path: FolderPath,
    pub(super) view: CompactView,
    inner: Rc<RefCell<FakeReadInner>>,
    wakes: Arc<Mutex<VecDeque<BranchWake>>>,
}

impl FakeReadControl {
    pub(super) fn is_cancelled(&self) -> bool {
        self.inner.borrow().cancelled
    }

    /// Holds a server permit. A cancelled read does too, until its worker ends.
    pub(super) fn in_flight(&self) -> bool {
        !self.inner.borrow().finished
    }

    fn of_branch(&self) -> bool {
        self.wake.scope_id.get() != 0
    }

    /// The worker of a cancelled read ends. Nobody takes its rows.
    pub(super) fn end_cancelled(&self) {
        assert!(self.is_cancelled());
        self.inner.borrow_mut().finished = true;
        self.wakes.lock().unwrap().push_back(self.wake);
    }

    pub(super) fn complete_ok(&self, snapshot: Snapshot) {
        self.inner.borrow_mut().finished = true;
        self.inner
            .borrow_mut()
            .events
            .push_back(ReaderEvent::Complete {
                id: self.id,
                result: Ok(snapshot),
            });
        self.wakes.lock().unwrap().push_back(self.wake);
    }

    pub(super) fn complete_err(&self, error: io::Error) {
        self.inner.borrow_mut().finished = true;
        self.inner
            .borrow_mut()
            .events
            .push_back(ReaderEvent::Complete {
                id: self.id,
                result: Err(error),
            });
        self.wakes.lock().unwrap().push_back(self.wake);
    }

    pub(super) fn push_stale_complete(&self, wrong_id: ReaderId, snapshot: Snapshot) {
        self.inner
            .borrow_mut()
            .events
            .push_back(ReaderEvent::Complete {
                id: wrong_id,
                result: Ok(snapshot),
            });
        self.wakes.lock().unwrap().push_back(self.wake);
    }
}

pub(super) struct FakeReadHandle {
    id: ReaderId,
    inner: Rc<RefCell<FakeReadInner>>,
}

impl ReadHandle for FakeReadHandle {
    fn id(&self) -> ReaderId {
        self.id
    }

    fn take_events(&mut self) -> Vec<ReaderEvent> {
        self.inner.borrow_mut().events.drain(..).collect()
    }

    fn cancel(&mut self) {
        self.inner.borrow_mut().cancelled = true;
    }
}

#[derive(Default)]
struct FakeWatchInner {
    signals: VecDeque<Signal>,
    dropped: bool,
}

#[derive(Clone)]
pub(super) struct FakeWatchControl {
    pub(super) wake: BranchWake,
    pub(super) path: FolderPath,
    inner: Rc<RefCell<FakeWatchInner>>,
    wakes: Arc<Mutex<VecDeque<BranchWake>>>,
}

impl FakeWatchControl {
    pub(super) fn emit(&self, signal: Signal) {
        self.inner.borrow_mut().signals.push_back(signal);
        self.wakes.lock().unwrap().push_back(self.wake);
    }

    pub(super) fn is_dropped(&self) -> bool {
        self.inner.borrow().dropped
    }
}

pub(super) struct FakeWatchHandle {
    inner: Rc<RefCell<FakeWatchInner>>,
}

impl WatchHandle for FakeWatchHandle {
    fn take(&mut self) -> Vec<Signal> {
        self.inner.borrow_mut().signals.drain(..).collect()
    }
}

impl Drop for FakeWatchHandle {
    fn drop(&mut self) {
        self.inner.borrow_mut().dropped = true;
    }
}

struct FakePendingWatchInner {
    result: Option<io::Result<FakeWatchHandle>>,
    in_flight: bool,
    cancelled: bool,
}

#[derive(Clone)]
pub(super) struct FakePendingWatchControl {
    pub(super) wake: BranchWake,
    pub(super) path: FolderPath,
    pub(super) options: WatchOptions,
    inner: Rc<RefCell<FakePendingWatchInner>>,
    wakes: Arc<Mutex<VecDeque<BranchWake>>>,
}

impl FakePendingWatchControl {
    pub(super) fn is_cancelled(&self) -> bool {
        self.inner.borrow().cancelled
    }

    pub(super) fn finish_ready(&self) -> FakeWatchControl {
        let watch_inner = Rc::new(RefCell::new(FakeWatchInner::default()));
        {
            let mut st = self.inner.borrow_mut();
            st.in_flight = false;
            if !st.cancelled {
                st.result = Some(Ok(FakeWatchHandle {
                    inner: Rc::clone(&watch_inner),
                }));
            }
        }
        self.wakes.lock().unwrap().push_back(self.wake);
        FakeWatchControl {
            wake: self.wake,
            path: self.path.clone(),
            inner: watch_inner,
            wakes: Arc::clone(&self.wakes),
        }
    }

    pub(super) fn finish_err(&self, err: io::Error) {
        {
            let mut st = self.inner.borrow_mut();
            st.in_flight = false;
            if !st.cancelled {
                st.result = Some(Err(err));
            }
        }
        self.wakes.lock().unwrap().push_back(self.wake);
    }
}

pub(super) struct FakePendingWatchHandle {
    inner: Rc<RefCell<FakePendingWatchInner>>,
}

impl PendingWatch for FakePendingWatchHandle {
    type Watch = FakeWatchHandle;

    fn poll_ready(&mut self) -> WatchStart<Self::Watch> {
        let mut st = self.inner.borrow_mut();
        match st.result.take() {
            None => WatchStart::Pending,
            Some(Ok(w)) => WatchStart::Ready(w),
            Some(Err(e)) => WatchStart::Failed(e),
        }
    }

    fn is_in_flight(&self) -> bool {
        self.inner.borrow().in_flight
    }

    fn cancel(&mut self) {
        let mut st = self.inner.borrow_mut();
        st.cancelled = true;
        st.result = None;
    }
}

#[derive(Default)]
pub(super) struct SharedFakeEnv {
    next_read_id: u64,
    pub(super) wakes: Arc<Mutex<VecDeque<BranchWake>>>,
    pub(super) reads: Vec<FakeReadControl>,
    pub(super) pending_watches: Vec<FakePendingWatchControl>,
    pub(super) server_busy_watch_paths: HashSet<PathBuf>,
    pub(super) quarantined_servers: HashMap<String, Instant>,
    pub(super) remote_drives: HashSet<char>,
    /// Treats POSIX paths as one share, so remote rules also run off Windows.
    pub(super) remote_posix: bool,
    pub(super) start_read_errors: BTreeMap<PathBuf, io::ErrorKind>,
    /// Reads the server admits at once. Unlimited when `None`.
    pub(super) permits: Option<usize>,
    /// Most permits that open folders ever held together. The root pane reads
    /// with scope 0 and is not counted.
    pub(super) most_by_branches: usize,
}

impl SharedFakeEnv {
    pub(super) fn new() -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            next_read_id: 1,
            ..Self::default()
        }))
    }

    pub(super) fn in_flight(&self) -> usize {
        self.reads.iter().filter(|read| read.in_flight()).count()
    }

    fn reads_of_branches(&self) -> impl Iterator<Item = &FakeReadControl> {
        let of_branch = |read: &&FakeReadControl| read.in_flight() && read.of_branch();
        self.reads.iter().filter(of_branch)
    }

    pub(super) fn held_by_branches(&self) -> usize {
        self.reads_of_branches().count()
    }

    pub(super) fn reads_for(&self, path: &Path) -> Vec<FakeReadControl> {
        self.reads
            .iter()
            .filter(|r| r.path.to_path_buf() == path)
            .cloned()
            .collect()
    }

    pub(super) fn latest_read_for(&self, path: &Path) -> Option<FakeReadControl> {
        self.reads_for(path).pop()
    }

    pub(super) fn watches_for(&self, path: &Path) -> Vec<FakePendingWatchControl> {
        self.pending_watches
            .iter()
            .filter(|w| w.path.to_path_buf() == path)
            .cloned()
            .collect()
    }

    pub(super) fn latest_watch_for(&self, path: &Path) -> Option<FakePendingWatchControl> {
        self.watches_for(path).pop()
    }

    pub(super) fn pop_wake(&self) -> Option<BranchWake> {
        self.wakes.lock().unwrap().pop_front()
    }

    pub(super) fn drain_wakes(&self) -> Vec<BranchWake> {
        self.wakes.lock().unwrap().drain(..).collect()
    }
}

#[derive(Clone)]
pub(super) struct FakeReader {
    wake: BranchWake,
    env: Rc<RefCell<SharedFakeEnv>>,
}

impl FolderReader for FakeReader {
    type Read = FakeReadHandle;

    fn start_read(
        &mut self,
        path: &FolderPath,
        _options: BatchOptions,
        view: CompactView,
    ) -> io::Result<Self::Read> {
        let mut env = self.env.borrow_mut();
        if let Some(kind) = env.start_read_errors.remove(&path.to_path_buf()) {
            return Err(io::Error::new(kind, "injected start_read error"));
        }
        if env
            .permits
            .is_some_and(|permits| env.in_flight() >= permits)
        {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let id = ReaderId::new(env.next_read_id);
        env.next_read_id += 1;
        let inner = Rc::new(RefCell::new(FakeReadInner::default()));
        let ctrl = FakeReadControl {
            id,
            wake: self.wake,
            path: path.clone(),
            view,
            inner: Rc::clone(&inner),
            wakes: Arc::clone(&env.wakes),
        };
        env.reads.push(ctrl);
        env.most_by_branches = env.most_by_branches.max(env.held_by_branches());
        Ok(FakeReadHandle { id, inner })
    }

    fn prepare(&self, rows: &Snapshot, view: CompactView) -> io::Result<ViewJob> {
        let wake = self.wake;
        let wakes = Arc::clone(&self.env.borrow().wakes);
        match rows {
            Snapshot::Prepared(compact) => compact.prepare_view(view, move || {
                wakes.lock().unwrap().push_back(wake);
            }),
        }
    }
}

#[derive(Clone)]
pub(super) struct FakeWatcher {
    wake: BranchWake,
    env: Rc<RefCell<SharedFakeEnv>>,
}

impl FolderWatcher for FakeWatcher {
    type Watch = FakeWatchHandle;
    type Pending = FakePendingWatchHandle;

    fn start_watch(
        &mut self,
        path: &FolderPath,
        options: WatchOptions,
    ) -> io::Result<WatchInit<Self::Pending>> {
        let mut env = self.env.borrow_mut();
        if env.server_busy_watch_paths.contains(&path.to_path_buf()) {
            return Ok(WatchInit::ServerBusy);
        }
        let inner = Rc::new(RefCell::new(FakePendingWatchInner {
            result: None,
            in_flight: true,
            cancelled: false,
        }));
        let ctrl = FakePendingWatchControl {
            wake: self.wake,
            path: path.clone(),
            options,
            inner: Rc::clone(&inner),
            wakes: Arc::clone(&env.wakes),
        };
        env.pending_watches.push(ctrl);
        Ok(WatchInit::Started(FakePendingWatchHandle { inner }))
    }
}

#[derive(Clone)]
pub(super) struct FakeReachability {
    env: Rc<RefCell<SharedFakeEnv>>,
}

impl FakeReachability {
    fn key_for(&self, location: &Location) -> Option<String> {
        let folder = location.as_folder()?;
        match folder.root() {
            PathRoot::Unc { server, .. } => Some(format!("unc:{}", server.to_ascii_lowercase())),
            PathRoot::Drive(letter) if self.env.borrow().remote_drives.contains(letter) => {
                Some(format!("drive:{}", letter.to_ascii_uppercase()))
            }
            PathRoot::Posix if self.env.borrow().remote_posix => Some("posix".into()),
            _ => None,
        }
    }
}

impl Reachability for FakeReachability {
    fn check(&self, location: &Location, now: Instant) -> Option<String> {
        let key = self.key_for(location)?;
        let env = self.env.borrow();
        let until = env.quarantined_servers.get(&key)?;
        if now < *until {
            Some(format!("Server {key} is quarantined"))
        } else {
            None
        }
    }

    fn record_timeout(&mut self, location: &Location, now: Instant) {
        if let Some(key) = self.key_for(location) {
            self.env
                .borrow_mut()
                .quarantined_servers
                .insert(key, now + Duration::from_secs(30));
        }
    }

    fn record_reachable(&mut self, location: &Location, _now: Instant) {
        if let Some(key) = self.key_for(location) {
            self.env.borrow_mut().quarantined_servers.remove(&key);
        }
    }

    fn is_remote(&self, location: &Location) -> bool {
        self.key_for(location).is_some()
    }

    fn remote_key(&self, location: &Location) -> Option<String> {
        self.key_for(location)
    }
}

pub(super) struct FakeBranchFactory {
    pub(super) env: Rc<RefCell<SharedFakeEnv>>,
    pub(super) created_wakes: Vec<BranchWake>,
}

impl FakeBranchFactory {
    pub(super) fn new() -> (Self, Rc<RefCell<SharedFakeEnv>>) {
        let env = SharedFakeEnv::new();
        (
            Self {
                env: Rc::clone(&env),
                created_wakes: Vec::new(),
            },
            env,
        )
    }
}

impl BranchFactory for FakeBranchFactory {
    type Reader = FakeReader;
    type Watcher = FakeWatcher;
    type Reachability = FakeReachability;

    fn create_branch(
        &mut self,
        wake: BranchWake,
    ) -> PaneListing<Self::Reader, Self::Watcher, Self::Reachability> {
        self.created_wakes.push(wake);
        PaneListing::with_reachability(
            FakeReader {
                wake,
                env: Rc::clone(&self.env),
            },
            FakeWatcher {
                wake,
                env: Rc::clone(&self.env),
            },
            FakeReachability {
                env: Rc::clone(&self.env),
            },
        )
    }

    fn reads_held(&self, _: &FolderPath) -> Vec<ReaderId> {
        let env = self.env.borrow();
        env.reads_of_branches().map(|read| read.id).collect()
    }
}

/// Convenience helper for building a `RootSnapshot` in tests.
pub(super) fn ready_root<'a>(
    folder: &'a FolderPath,
    generation: Generation,
    source: &'a dyn ListingSource,
    view: CompactView,
) -> RootSnapshot<'a> {
    RootSnapshot {
        folder,
        generation,
        phase: RootPhase::Ready,
        view,
        source: Some(source),
        share: false,
        share_read: None,
    }
}
