//! Process-wide network host reachability cache, deadlines, per-server concurrency caps,
//! and abandoned-operation cancellation (PLAN §3.10, §5.1–5.2, §8 risk 8).
//!
//! Everything here is safe (`#![forbid(unsafe_code)]`), portable, and deterministic:
//! - No wall-clock reads in the state machines or reachability cache: callers pass `now: Instant`.
//! - No synchronous drive/network queries: mapped-drive classification comes from an injected
//!   [`DriveClassifier`] (M1 task 10's volume monitor populates [`MappedDriveTable`] later).
//! - Platform synchronous I/O cancellation (`CancelSynchronousIo` on Windows) sits behind
//!   [`SyncIoCanceller`], implemented in `mdfile-win`.

#[cfg(test)]
mod tests;

use crate::listing::{self, MAX_PENDING_WATCHES_PER_SERVER, Reachability};
use crate::location::{FolderPath, Location, PathRoot};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Duration a timed-out or unreachable host stays marked unreachable for every consumer
/// (tabs, sidebar, completion) per PLAN §3.10.
pub const UNREACHABLE_TTL: Duration = Duration::from_secs(30);

/// Default deadline for folder read operations (matches `listing::TIMEOUT_AFTER`).
pub const DEFAULT_READ_DEADLINE: Duration = listing::TIMEOUT_AFTER;

/// Default deadline for background watcher registration (matches `listing::WATCH_START_TIMEOUT`).
pub const DEFAULT_WATCH_DEADLINE: Duration = listing::WATCH_START_TIMEOUT;

/// Default deadline for path stat / metadata probes.
pub const DEFAULT_STAT_DEADLINE: Duration = Duration::from_secs(5);

/// Default deadline for address-bar folder completion lookups.
pub const DEFAULT_COMPLETION_DEADLINE: Duration = Duration::from_secs(2);

/// Default per-server cap on concurrent blocking operations (reads, stats, completions),
/// including abandoned operations whose worker thread has not yet returned.
pub const DEFAULT_MAX_OPS_PER_SERVER: usize = 2;

/// Default per-server cap on concurrent background watcher registrations.
pub const DEFAULT_MAX_WATCHES_PER_SERVER: usize = MAX_PENDING_WATCHES_PER_SERVER;

/// Default global cap on concurrent remote blocking operations across all servers so
/// many dead servers cannot spawn threads without bound.
pub const DEFAULT_MAX_TOTAL_REMOTE_OPS: usize = 8;

/// Default cap on concurrent local blocking operations in the local lane (PLAN §5.2: 4 workers).
pub const DEFAULT_MAX_LOCAL_OPS: usize = 4;

// --- Server keys & mapped-drive classification seam -------------------------

/// Canonical key identifying a remote file server (or an unresolved mapped network drive).
///
/// Format matches [`Reachability::remote_key`]:
/// - UNC hosts (direct or resolved mapped-drive target): `"unc:<ascii-lowercased-server>"`
/// - Mapped network drives whose UNC target is unknown: `"drive:<ASCII-UPPERCASE-LETTER>"`
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServerKey(String);

impl ServerKey {
    /// Builds a server key for a UNC host name or IP address (ASCII-lowercased).
    pub fn unc(server: &str) -> Self {
        Self(format!("unc:{}", server.to_ascii_lowercase()))
    }

    /// Builds a fallback server key for a mapped network drive whose UNC target is unknown.
    pub fn drive(letter: char) -> Self {
        Self(format!("drive:{}", letter.to_ascii_uppercase()))
    }

    /// Wraps a canonical key string (such as one returned by [`Reachability::remote_key`]).
    pub(crate) fn from_raw(raw: &str) -> Self {
        Self(raw.to_owned())
    }

    /// The canonical key string (`"unc:..."` or `"drive:..."`).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the key and returns its underlying string.
    pub fn into_string(self) -> String {
        self.0
    }

    /// Human-readable server or drive label for error messages (strips the internal prefix).
    pub fn display_host(&self) -> &str {
        if let Some(host) = self.0.strip_prefix("unc:") {
            host
        } else if let Some(letter) = self.0.strip_prefix("drive:") {
            letter
        } else {
            &self.0
        }
    }
}

impl fmt::Display for ServerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Classification of a Windows drive letter supplied by an external volume source
/// (M1 task 10's F4 volume monitor), without synchronous drive queries in the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveRemote {
    /// Local (non-network) drive.
    Local,
    /// Mapped network drive whose underlying UNC target server is known (e.g. `Z:` → `\\nas\media`).
    /// Shares reachability entries and per-server caps with direct UNC paths to `server`.
    MappedUnc { server: String },
    /// Mapped network drive whose UNC target server is not yet known; keyed by drive letter.
    RemoteUnknownServer,
}

/// Injected seam classifying drive letters into local vs remote targets.
///
/// Implementations must never perform synchronous disk or network I/O on the caller's thread.
pub trait DriveClassifier: Send + Sync {
    /// Classifies an ASCII drive letter (callers pass uppercase, implementations should handle any case).
    fn classify_drive(&self, drive_letter: char) -> DriveRemote;

    /// Returns the remote [`ServerKey`] for `path`, or `None` for local paths.
    fn server_key_for_folder(&self, path: &FolderPath) -> Option<ServerKey> {
        match path.root() {
            PathRoot::Unc { server, .. } => Some(ServerKey::unc(server)),
            PathRoot::Drive(letter) => match self.classify_drive(letter.to_ascii_uppercase()) {
                DriveRemote::Local => None,
                DriveRemote::MappedUnc { server } => {
                    let trimmed = server.trim();
                    if trimmed.is_empty() {
                        Some(ServerKey::drive(*letter))
                    } else {
                        Some(ServerKey::unc(trimmed))
                    }
                }
                DriveRemote::RemoteUnknownServer => Some(ServerKey::drive(*letter)),
            },
            PathRoot::Posix => None,
        }
    }

    /// Returns the remote [`ServerKey`] for `location`, or `None` for local or non-folder locations.
    fn server_key_for_location(&self, location: &Location) -> Option<ServerKey> {
        location
            .as_folder()
            .and_then(|folder| self.server_key_for_folder(folder))
    }
}

/// Default [`DriveClassifier`] that treats only UNC paths as remote and all drive letters as local.
#[derive(Clone, Copy, Debug, Default)]
pub struct UncOnlyClassifier;

impl DriveClassifier for UncOnlyClassifier {
    fn classify_drive(&self, _drive_letter: char) -> DriveRemote {
        DriveRemote::Local
    }
}

/// Thread-safe, dynamically updated drive-letter mapping table for M1 task 10's volume monitor.
///
/// Cheaply [`Clone`]-able; all clones share the same underlying table so background volume
/// arrival/removal updates become visible immediately to every pane, sidebar, and completion
/// consumer without synchronous OS queries.
#[derive(Clone, Default)]
pub struct MappedDriveTable {
    inner: Arc<Mutex<HashMap<char, DriveRemote>>>,
}

impl fmt::Debug for MappedDriveTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("MappedDriveTable")
            .field("drives", &*map)
            .finish()
    }
}

impl MappedDriveTable {
    /// Creates an empty drive table (all drive letters default to [`DriveRemote::Local`]).
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the classification of `drive_letter`. Passing [`DriveRemote::Local`] removes any
    /// previous remote mapping for that letter.
    pub fn set_drive(&self, drive_letter: char, kind: DriveRemote) {
        if !drive_letter.is_ascii_alphabetic() {
            return;
        }
        let letter = drive_letter.to_ascii_uppercase();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if kind == DriveRemote::Local {
            map.remove(&letter);
        } else {
            map.insert(letter, kind);
        }
    }

    /// Maps `drive_letter` to a known UNC server name or IP address (e.g. `"nas"` or `"192.0.2.1"`).
    pub fn set_mapped_unc(&self, drive_letter: char, server: impl Into<String>) {
        self.set_drive(
            drive_letter,
            DriveRemote::MappedUnc {
                server: server.into(),
            },
        );
    }

    /// Extracts the UNC server from a Windows remote target string (such as `\\nas\media`,
    /// `//nas/media`, or `\\?\UNC\nas\media`) and maps `drive_letter` to it.
    ///
    /// Returns `true` if a server name was extracted and stored, `false` if `unc_target` was not
    /// a valid UNC target.
    pub fn set_mapped_unc_path(&self, drive_letter: char, unc_target: &str) -> bool {
        let Some(server) = extract_unc_server(unc_target) else {
            return false;
        };
        self.set_mapped_unc(drive_letter, server);
        true
    }

    /// Marks `drive_letter` as a remote network drive whose UNC server target is unknown.
    pub fn set_remote_unknown(&self, drive_letter: char) {
        self.set_drive(drive_letter, DriveRemote::RemoteUnknownServer);
    }

    /// Removes any remote mapping for `drive_letter` (treating it as local again).
    pub fn remove_drive(&self, drive_letter: char) {
        self.set_drive(drive_letter, DriveRemote::Local);
    }

    /// Clears all mapped-drive entries.
    pub fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl DriveClassifier for MappedDriveTable {
    fn classify_drive(&self, drive_letter: char) -> DriveRemote {
        let letter = drive_letter.to_ascii_uppercase();
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&letter)
            .cloned()
            .unwrap_or(DriveRemote::Local)
    }
}

fn extract_unc_server(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let rest = if let Some(after_verbatim) = trimmed.strip_prefix(r"\\?\") {
        let head = after_verbatim.as_bytes().get(..4)?;
        if !head.eq_ignore_ascii_case(b"UNC\\") {
            return None;
        }
        &after_verbatim[4..]
    } else if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        &trimmed[2..]
    } else {
        return None;
    };
    let server = rest.split(['\\', '/']).next().unwrap_or("").trim();
    if server.is_empty() || server == "." || server == ".." {
        None
    } else {
        Some(server)
    }
}

// --- Process-wide Host Reachability Cache -----------------------------------

/// Active negative-cache entry recording that a server timed out or failed as unreachable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreachableEntry {
    pub server: ServerKey,
    pub marked_at: Instant,
    pub until: Instant,
}

impl UnreachableEntry {
    /// Remaining time before probes are allowed again at `now`.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.until.saturating_duration_since(now)
    }

    /// User-facing reason string explaining why the host was short-circuited.
    pub fn reason(&self) -> String {
        format!(
            "Host {} is temporarily marked unreachable after a recent timeout.",
            self.server.display_host()
        )
    }
}

/// Process-wide cache of recently unreachable network hosts (PLAN §3.10).
///
/// - Keyed by [`ServerKey`] (UNC server, or the UNC target of a mapped drive via [`DriveClassifier`]).
/// - A timeout or network-unreachable failure marks the server unreachable for [`UNREACHABLE_TTL`]
///   (30 s) across every consumer sharing clones of this cache (tabs, panes, sidebar, completion).
/// - Any successful response clears the entry immediately.
/// - Purely driven by caller-supplied `now: Instant` (zero system-clock reads).
#[derive(Clone)]
pub struct ReachabilityCache {
    classifier: Arc<dyn DriveClassifier>,
    ttl: Duration,
    unreachable: Arc<Mutex<HashMap<ServerKey, UnreachableEntry>>>,
}

impl fmt::Debug for ReachabilityCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        f.debug_struct("ReachabilityCache")
            .field("ttl", &self.ttl)
            .field("entries", &count)
            .finish()
    }
}

impl Default for ReachabilityCache {
    fn default() -> Self {
        Self::unc_only()
    }
}

impl ReachabilityCache {
    /// Creates a cache using `classifier` and the default 30 s [`UNREACHABLE_TTL`].
    pub fn new(classifier: Arc<dyn DriveClassifier>) -> Self {
        Self::with_ttl(classifier, UNREACHABLE_TTL)
    }

    /// Creates a cache with a custom TTL (useful for tests or custom policies).
    pub fn with_ttl(classifier: Arc<dyn DriveClassifier>, ttl: Duration) -> Self {
        Self {
            classifier,
            ttl,
            unreachable: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Creates a cache classifying only UNC paths as remote (default 30 s TTL).
    pub fn unc_only() -> Self {
        Self::new(Arc::new(UncOnlyClassifier))
    }

    /// Returns the configured unreachable TTL.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Returns the injected drive classifier.
    pub fn classifier(&self) -> &Arc<dyn DriveClassifier> {
        &self.classifier
    }

    /// Resolves `location` to its remote [`ServerKey`], or `None` if local.
    pub fn server_key(&self, location: &Location) -> Option<ServerKey> {
        self.classifier.server_key_for_location(location)
    }

    /// Resolves `path` to its remote [`ServerKey`], or `None` if local.
    pub fn server_key_for_folder(&self, path: &FolderPath) -> Option<ServerKey> {
        self.classifier.server_key_for_folder(path)
    }

    /// Returns `true` if `location` is backed by a remote/network server.
    pub fn is_remote_location(&self, location: &Location) -> bool {
        self.server_key(location).is_some()
    }

    /// Checks whether `server` is currently marked unreachable at `now`.
    ///
    /// Expired entries (`now >= entry.until`) are lazily pruned and return `None`.
    pub fn check_server(&self, server: &ServerKey, now: Instant) -> Option<UnreachableEntry> {
        let mut map = self.unreachable.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(server) {
            Some(entry) if now < entry.until => Some(entry.clone()),
            Some(_) => {
                map.remove(server);
                None
            }
            None => None,
        }
    }

    /// Checks whether `location`'s server is currently marked unreachable at `now`.
    /// Always returns `None` for local locations.
    pub fn check_location(&self, location: &Location, now: Instant) -> Option<UnreachableEntry> {
        let key = self.server_key(location)?;
        self.check_server(&key, now)
    }

    /// Marks `server` unreachable from `now` until `now + self.ttl`.
    pub fn record_timeout_server(&self, server: &ServerKey, now: Instant) {
        let until = now.checked_add(self.ttl).unwrap_or(now);
        let entry = UnreachableEntry {
            server: server.clone(),
            marked_at: now,
            until,
        };
        self.unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(server.clone(), entry);
    }

    /// Marks `location`'s server unreachable for `self.ttl` starting at `now`.
    /// Local locations are ignored.
    pub fn record_timeout_location(&self, location: &Location, now: Instant) {
        if let Some(key) = self.server_key(location) {
            self.record_timeout_server(&key, now);
        }
    }

    /// Clears any unreachable mark for `server` immediately.
    pub fn record_reachable_server(&self, server: &ServerKey, _now: Instant) {
        self.unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(server);
    }

    /// Clears any unreachable mark for `location`'s server immediately.
    pub fn record_reachable_location(&self, location: &Location, now: Instant) {
        if let Some(key) = self.server_key(location) {
            self.record_reachable_server(&key, now);
        }
    }

    /// Removes all entries whose unreachable window has expired at `now`.
    /// Returns the number of entries pruned.
    pub fn prune_expired(&self, now: Instant) -> usize {
        let mut map = self.unreachable.lock().unwrap_or_else(|e| e.into_inner());
        let before = map.len();
        map.retain(|_, entry| now < entry.until);
        before - map.len()
    }

    /// Clears the unreachable mark for a specific server.
    pub fn clear_server(&self, server: &ServerKey) {
        self.unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(server);
    }

    /// Clears all unreachable entries.
    pub fn clear_all(&self) {
        self.unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Returns the number of servers still marked unreachable at `now`.
    pub fn active_unreachable_count(&self, now: Instant) -> usize {
        let map = self.unreachable.lock().unwrap_or_else(|e| e.into_inner());
        map.values().filter(|entry| now < entry.until).count()
    }
}

impl Reachability for ReachabilityCache {
    fn is_remote(&self, location: &Location) -> bool {
        self.is_remote_location(location)
    }

    fn remote_key(&self, location: &Location) -> Option<String> {
        self.server_key(location).map(ServerKey::into_string)
    }

    fn check(&self, location: &Location, now: Instant) -> Option<String> {
        self.check_location(location, now)
            .map(|entry| entry.reason())
    }

    fn record_reachable(&mut self, location: &Location, now: Instant) {
        self.record_reachable_location(location, now);
    }

    fn record_timeout(&mut self, location: &Location, now: Instant) {
        self.record_timeout_location(location, now);
    }
}

// --- Platform Synchronous I/O Cancellation Seam -----------------------------

/// Outcome of requesting synchronous I/O cancellation on a worker thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelIoOutcome {
    /// The OS accepted a cancellation request for pending synchronous I/O.
    Cancelled,
    /// The worker thread had no cancellable synchronous I/O pending at that instant.
    NotPending,
    /// This platform or backend does not support synchronous I/O cancellation.
    Unsupported,
    /// The OS rejected the cancellation request.
    Failed,
}

/// Opaque handle to a worker thread whose synchronous OS I/O can be cancelled.
pub trait ThreadIoCancel: Send + Sync {
    /// Requests cancellation of pending synchronous I/O on the captured thread.
    /// Must be non-blocking.
    fn cancel_synchronous_io(&self) -> CancelIoOutcome;
}

/// Platform seam for capturing a thread cancel handle on worker entry and cancelling
/// stuck synchronous OS I/O (implemented with Win32 `CancelSynchronousIo` in `mdfile-win`).
pub trait SyncIoCanceller: Send + Sync {
    /// Captures a cancel handle for the calling worker thread, or `None` if unsupported.
    fn capture_current_thread(&self) -> Option<Box<dyn ThreadIoCancel>>;
}

/// Portable no-op [`SyncIoCanceller`] used when platform cancellation is unavailable or in tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopSyncIoCanceller;

impl SyncIoCanceller for NoopSyncIoCanceller {
    fn capture_current_thread(&self) -> Option<Box<dyn ThreadIoCancel>> {
        None
    }
}

struct CancelState {
    cancelled: bool,
    thread_handle: Option<Box<dyn ThreadIoCancel>>,
}

/// Shared cancellation signal linking a UI/caller handle to one in-flight worker operation.
///
/// Synchronizes [`Self::cancel`] with [`CancelScopeGuard::drop`] under one mutex so a late
/// cancel never targets a closed handle or an unrelated operation if a thread is reused.
#[derive(Clone)]
pub struct CancelSignal {
    state: Arc<Mutex<CancelState>>,
}

impl fmt::Debug for CancelSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cancelled = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled;
        f.debug_struct("CancelSignal")
            .field("cancelled", &cancelled)
            .finish()
    }
}

impl Default for CancelSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelSignal {
    /// Creates an active (non-cancelled) signal.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CancelState {
                cancelled: false,
                thread_handle: None,
            })),
        }
    }

    /// Returns `true` if cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled
    }

    /// Marks the operation cancelled and, if the worker is currently inside a cancellable
    /// scope, invokes [`ThreadIoCancel::cancel_synchronous_io`] without blocking.
    pub fn cancel(&self) -> CancelIoOutcome {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = state;
        state.cancelled = true;
        match state.thread_handle.as_deref() {
            Some(handle) => handle.cancel_synchronous_io(),
            None => CancelIoOutcome::NotPending,
        }
    }

    /// Enters a cancellable blocking I/O scope on the current worker thread.
    ///
    /// Returns `None` immediately if the signal was already cancelled before entry, allowing
    /// the worker to skip the blocking OS call altogether. Otherwise returns a RAII
    /// [`CancelScopeGuard`] that clears and closes the thread handle on drop.
    pub fn enter_scope(&self, canceller: &dyn SyncIoCanceller) -> Option<CancelScopeGuard> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.cancelled {
            return None;
        }
        state.thread_handle = canceller.capture_current_thread();
        Some(CancelScopeGuard {
            state: Arc::clone(&self.state),
        })
    }
}

/// RAII guard keeping a worker thread's [`ThreadIoCancel`] handle registered only for the
/// duration of one blocking OS operation.
pub struct CancelScopeGuard {
    state: Arc<Mutex<CancelState>>,
}

impl Drop for CancelScopeGuard {
    fn drop(&mut self) {
        let handle = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.thread_handle.take()
        };
        drop(handle);
    }
}

// --- Per-Server Concurrency Limiter & Permits -------------------------------

/// Category of blocking operation governed by [`NetServices`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// Streaming or full directory enumeration.
    FolderRead,
    /// Background filesystem watcher registration.
    WatchRegister,
    /// Path metadata / existence probe.
    Stat,
    /// Address-bar folder completion lookup.
    Completion,
}

impl OpKind {
    /// Returns `true` if this operation occupies the watcher-registration bucket.
    pub const fn is_watch(self) -> bool {
        matches!(self, Self::WatchRegister)
    }

    /// Returns the default deadline for this operation kind from `config`.
    pub const fn default_deadline(self, config: &NetConfig) -> Duration {
        match self {
            Self::FolderRead => config.read_deadline,
            Self::WatchRegister => config.watch_deadline,
            Self::Stat => config.stat_deadline,
            Self::Completion => config.completion_deadline,
        }
    }
}

/// Configuration for process-wide network reachability, deadlines, and concurrency caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetConfig {
    /// How long a timed-out server remains marked unreachable (PLAN §3.10: 30 s).
    pub unreachable_ttl: Duration,
    /// Maximum concurrent blocking ops (reads, stats, completions) per remote server,
    /// including abandoned ops whose worker has not yet returned.
    pub max_ops_per_server: usize,
    /// Maximum concurrent watcher registrations per remote server, including abandoned ones.
    pub max_watches_per_server: usize,
    /// Global ceiling on concurrent remote blocking ops across all servers.
    pub max_total_remote_ops: usize,
    /// Ceiling on concurrent local blocking ops in the separate local lane.
    pub max_local_ops: usize,
    pub read_deadline: Duration,
    pub watch_deadline: Duration,
    pub stat_deadline: Duration,
    pub completion_deadline: Duration,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            unreachable_ttl: UNREACHABLE_TTL,
            max_ops_per_server: DEFAULT_MAX_OPS_PER_SERVER,
            max_watches_per_server: DEFAULT_MAX_WATCHES_PER_SERVER,
            max_total_remote_ops: DEFAULT_MAX_TOTAL_REMOTE_OPS,
            max_local_ops: DEFAULT_MAX_LOCAL_OPS,
            read_deadline: DEFAULT_READ_DEADLINE,
            watch_deadline: DEFAULT_WATCH_DEADLINE,
            stat_deadline: DEFAULT_STAT_DEADLINE,
            completion_deadline: DEFAULT_COMPLETION_DEADLINE,
        }
    }
}

/// Snapshot of active and abandoned operations currently held against a remote server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerUsage {
    /// Non-abandoned blocking ops (reads, stats, completions) currently running.
    pub active_ops: usize,
    /// Abandoned blocking ops whose worker thread has not yet returned.
    pub abandoned_ops: usize,
    /// Non-abandoned watcher registrations currently running.
    pub active_watches: usize,
    /// Abandoned watcher registrations whose worker thread has not yet returned.
    pub abandoned_watches: usize,
}

impl ServerUsage {
    /// Total blocking ops counted against `max_ops_per_server`.
    pub const fn total_ops(&self) -> usize {
        self.active_ops + self.abandoned_ops
    }

    /// Total watcher registrations counted against `max_watches_per_server`.
    pub const fn total_watches(&self) -> usize {
        self.active_watches + self.abandoned_watches
    }

    fn is_empty(&self) -> bool {
        self.total_ops() == 0 && self.total_watches() == 0
    }
}

/// Returned when a blocking operation cannot start because the per-server or lane concurrency
/// cap is already full (including abandoned workers that have not yet returned).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerBusyError {
    /// The saturated remote server, or `None` if a lane-wide cap (remote global or local) was hit.
    pub server: Option<ServerKey>,
    pub kind: OpKind,
    pub in_flight: usize,
    pub abandoned: usize,
    pub limit: usize,
}

impl fmt::Display for ServerBusyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.server {
            Some(server) => write!(
                f,
                "Server {} is busy ({}/{} in-flight, {} abandoned).",
                server.display_host(),
                self.in_flight,
                self.limit,
                self.abandoned
            ),
            None => write!(
                f,
                "Worker lane is busy ({}/{} in-flight, {} abandoned).",
                self.in_flight, self.limit, self.abandoned
            ),
        }
    }
}

impl std::error::Error for ServerBusyError {}

/// Returns `true` if `err` wraps a [`ServerBusyError`] (used by `listing` to surface
/// `ListingErrorKind::Busy` without falsely marking the host unreachable).
pub fn is_server_busy_io_error(err: &io::Error) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = err
        .get_ref()
        .map(|e| e as &(dyn std::error::Error + 'static));
    let mut depth = 0usize;
    while let Some(source) = current {
        if depth >= 16 {
            break;
        }
        depth += 1;
        if source.downcast_ref::<ServerBusyError>().is_some() {
            return true;
        }
        current = source.source();
    }
    false
}

struct PermitRecord {
    server: Option<ServerKey>,
    kind: OpKind,
    abandoned: bool,
}

struct LimiterState {
    next_id: u64,
    by_server: HashMap<ServerKey, ServerUsage>,
    total_remote_ops: usize,
    abandoned_remote_ops: usize,
    local_ops: usize,
    abandoned_local_ops: usize,
    permits: HashMap<u64, PermitRecord>,
}

impl LimiterState {
    fn new() -> Self {
        Self {
            next_id: 1,
            by_server: HashMap::new(),
            total_remote_ops: 0,
            abandoned_remote_ops: 0,
            local_ops: 0,
            abandoned_local_ops: 0,
            permits: HashMap::new(),
        }
    }
}

/// Process-wide per-server and lane concurrency limiter.
///
/// Cheaply [`Clone`]-able; shared across all tabs, panes, and windows in the process.
#[derive(Clone)]
pub struct ServerLimiter {
    config: NetConfig,
    state: Arc<Mutex<LimiterState>>,
}

impl fmt::Debug for ServerLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("ServerLimiter")
            .field("config", &self.config)
            .field("total_remote_ops", &st.total_remote_ops)
            .field("local_ops", &st.local_ops)
            .field("servers_active", &st.by_server.len())
            .finish()
    }
}

impl Default for ServerLimiter {
    fn default() -> Self {
        Self::new(NetConfig::default())
    }
}

impl ServerLimiter {
    /// Creates a limiter with the given [`NetConfig`].
    pub fn new(config: NetConfig) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(LimiterState::new())),
        }
    }

    /// Returns the limiter's configuration.
    pub fn config(&self) -> NetConfig {
        self.config
    }

    /// Attempts to acquire an execution slot for `kind` on `server` (`None` = local lane).
    ///
    /// Returns `(ServerPermit, PermitHandle)`:
    /// - Move [`ServerPermit`] into the worker so the slot remains occupied until the worker
    ///   actually returns (even after cancellation or abandonment).
    /// - Keep [`PermitHandle`] on the caller side to mark the permit abandoned on timeout/cancel.
    pub fn try_acquire(
        &self,
        server: Option<ServerKey>,
        kind: OpKind,
    ) -> Result<(ServerPermit, PermitHandle), ServerBusyError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());

        match &server {
            Some(key) if kind.is_watch() => {
                let usage = st.by_server.get(key).copied().unwrap_or_default();
                let limit = self.config.max_watches_per_server;
                if usage.total_watches() >= limit {
                    return Err(ServerBusyError {
                        server: Some(key.clone()),
                        kind,
                        in_flight: usage.total_watches(),
                        abandoned: usage.abandoned_watches,
                        limit,
                    });
                }
                st.by_server.entry(key.clone()).or_default().active_watches += 1;
            }
            Some(key) => {
                let usage = st.by_server.get(key).copied().unwrap_or_default();
                let per_server_limit = self.config.max_ops_per_server;
                if usage.total_ops() >= per_server_limit {
                    return Err(ServerBusyError {
                        server: Some(key.clone()),
                        kind,
                        in_flight: usage.total_ops(),
                        abandoned: usage.abandoned_ops,
                        limit: per_server_limit,
                    });
                }
                let global_limit = self.config.max_total_remote_ops;
                if st.total_remote_ops >= global_limit {
                    return Err(ServerBusyError {
                        server: None,
                        kind,
                        in_flight: st.total_remote_ops,
                        abandoned: st.abandoned_remote_ops,
                        limit: global_limit,
                    });
                }
                st.by_server.entry(key.clone()).or_default().active_ops += 1;
                st.total_remote_ops += 1;
            }
            None if kind.is_watch() => {
                // Local watches are bounded by the toolkit's watcher limit, not remote caps.
            }
            None => {
                let local_limit = self.config.max_local_ops;
                if st.local_ops >= local_limit {
                    return Err(ServerBusyError {
                        server: None,
                        kind,
                        in_flight: st.local_ops,
                        abandoned: st.abandoned_local_ops,
                        limit: local_limit,
                    });
                }
                st.local_ops += 1;
            }
        }

        let id = st.next_id;
        st.next_id += 1;
        st.permits.insert(
            id,
            PermitRecord {
                server,
                kind,
                abandoned: false,
            },
        );

        let permit = ServerPermit {
            state: Arc::clone(&self.state),
            id,
        };
        let handle = PermitHandle {
            state: Arc::clone(&self.state),
            id,
        };
        Ok((permit, handle))
    }

    /// Returns current active and abandoned counts for `server`.
    pub fn usage(&self, server: &ServerKey) -> ServerUsage {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_server
            .get(server)
            .copied()
            .unwrap_or_default()
    }

    /// Returns total in-flight blocking ops (active + abandoned) for `server`.
    pub fn in_flight_ops(&self, server: &ServerKey) -> usize {
        self.usage(server).total_ops()
    }

    /// Returns abandoned blocking ops whose worker has not yet returned for `server`.
    pub fn abandoned_ops(&self, server: &ServerKey) -> usize {
        self.usage(server).abandoned_ops
    }

    /// Returns total in-flight watcher registrations (active + abandoned) for `server`.
    pub fn in_flight_watches(&self, server: &ServerKey) -> usize {
        self.usage(server).total_watches()
    }

    /// Returns total remote blocking ops across all servers (active + abandoned).
    pub fn total_remote_ops(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_remote_ops
    }

    /// Returns total local blocking ops currently running in the local lane.
    pub fn local_ops(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .local_ops
    }
}

/// RAII permit owned by a worker thread; releases the server/lane slot only when dropped.
pub struct ServerPermit {
    state: Arc<Mutex<LimiterState>>,
    id: u64,
}

impl Drop for ServerPermit {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = st.permits.remove(&self.id) else {
            return;
        };
        match (rec.server, rec.kind.is_watch()) {
            (Some(key), true) => {
                if let Some(usage) = st.by_server.get_mut(&key) {
                    if rec.abandoned {
                        usage.abandoned_watches = usage.abandoned_watches.saturating_sub(1);
                    } else {
                        usage.active_watches = usage.active_watches.saturating_sub(1);
                    }
                    if usage.is_empty() {
                        st.by_server.remove(&key);
                    }
                }
            }
            (Some(key), false) => {
                st.total_remote_ops = st.total_remote_ops.saturating_sub(1);
                if rec.abandoned {
                    st.abandoned_remote_ops = st.abandoned_remote_ops.saturating_sub(1);
                }
                if let Some(usage) = st.by_server.get_mut(&key) {
                    if rec.abandoned {
                        usage.abandoned_ops = usage.abandoned_ops.saturating_sub(1);
                    } else {
                        usage.active_ops = usage.active_ops.saturating_sub(1);
                    }
                    if usage.is_empty() {
                        st.by_server.remove(&key);
                    }
                }
            }
            (None, true) => {}
            (None, false) => {
                st.local_ops = st.local_ops.saturating_sub(1);
                if rec.abandoned {
                    st.abandoned_local_ops = st.abandoned_local_ops.saturating_sub(1);
                }
            }
        }
    }
}

/// Caller-side handle for transitioning an in-flight [`ServerPermit`] from active to abandoned
/// without releasing the slot until the worker returns and drops the [`ServerPermit`].
#[derive(Clone)]
pub struct PermitHandle {
    state: Arc<Mutex<LimiterState>>,
    id: u64,
}

impl PermitHandle {
    /// Marks the permit abandoned if its worker is still running.
    ///
    /// The slot remains counted against the per-server and lane caps until the worker drops
    /// its [`ServerPermit`].
    pub fn mark_abandoned(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = st.permits.get_mut(&self.id) else {
            return;
        };
        if rec.abandoned {
            return;
        }
        rec.abandoned = true;
        let server = rec.server.clone();
        let is_watch = rec.kind.is_watch();

        match (server, is_watch) {
            (Some(key), true) => {
                if let Some(usage) = st.by_server.get_mut(&key) {
                    usage.active_watches = usage.active_watches.saturating_sub(1);
                    usage.abandoned_watches += 1;
                }
            }
            (Some(key), false) => {
                st.abandoned_remote_ops += 1;
                if let Some(usage) = st.by_server.get_mut(&key) {
                    usage.active_ops = usage.active_ops.saturating_sub(1);
                    usage.abandoned_ops += 1;
                }
            }
            (None, true) => {}
            (None, false) => {
                st.abandoned_local_ops += 1;
            }
        }
    }

    /// Returns `true` while the worker still holds the underlying [`ServerPermit`].
    pub fn is_in_flight(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .permits
            .contains_key(&self.id)
    }
}

// --- Process-Wide Network Services & Bounded Operations ---------------------

/// Monotonic generation tag attached to a blocking operation so stale completions are dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpGeneration(u64);

impl OpGeneration {
    /// Creates a generation tag from a raw numeric value.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the numeric generation value.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the next monotonic generation.
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Reason a blocking operation was rejected before spawning work.
#[derive(Debug)]
pub enum StartOpError {
    /// The target server is currently within its 30 s unreachable window.
    Unreachable(UnreachableEntry),
    /// The per-server or lane concurrency cap is full.
    Busy(ServerBusyError),
    /// Spawning the OS worker thread failed.
    Spawn(io::Error),
}

impl fmt::Display for StartOpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(entry) => f.write_str(&entry.reason()),
            Self::Busy(busy) => write!(f, "{busy}"),
            Self::Spawn(err) => write!(f, "Failed to start background worker: {err}"),
        }
    }
}

impl std::error::Error for StartOpError {}

/// Outcome of polling a [`PendingOp`] at `now`.
#[derive(Debug, PartialEq, Eq)]
pub enum OpPoll<T> {
    /// The worker is still running and has not passed its deadline.
    Pending,
    /// The worker completed before the deadline with `T`.
    Completed(T),
    /// The operation passed its deadline and was abandoned (with `CancelSynchronousIo` requested
    /// and the remote host marked unreachable for 30 s). Its slot stays held until the worker returns.
    TimedOut { cancel_outcome: CancelIoOutcome },
    /// The operation was already abandoned or completed earlier.
    Abandoned,
}

struct OpShared<T> {
    abandoned: bool,
    result: Option<T>,
}

/// Worker side of a bounded blocking operation (either moved into a real worker thread or
/// driven directly in headless unit tests to simulate slow/hung blocking calls).
pub struct OpWorker<T> {
    permit: Option<ServerPermit>,
    cancel: CancelSignal,
    shared: Arc<Mutex<OpShared<T>>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    had_remote_slot: bool,
}

impl<T> OpWorker<T> {
    /// Returns a reference to the shared cancellation signal.
    pub fn cancel_signal(&self) -> &CancelSignal {
        &self.cancel
    }

    /// Returns `true` if the caller has cancelled or timed out this operation.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Enters a cancellable scope on the current thread (useful when driving a fake worker in tests).
    pub fn enter_cancel_scope(&self, canceller: &dyn SyncIoCanceller) -> Option<CancelScopeGuard> {
        self.cancel.enter_scope(canceller)
    }

    /// Runs `work` inside a [`CancelScopeGuard`], delivers the result only if still live,
    /// drops the [`ServerPermit`] before waking, and wakes the caller.
    pub fn run_with_canceller(
        self,
        canceller: &dyn SyncIoCanceller,
        work: impl FnOnce(&CancelSignal) -> T,
    ) {
        let Some(scope) = self.cancel.enter_scope(canceller) else {
            // Cancelled before entering the blocking OS call; drop permit and wake.
            self.abort();
            return;
        };
        let output = work(&self.cancel);
        // Close the thread cancel handle before publishing or returning.
        drop(scope);
        self.finish(output);
    }

    /// Delivers `output` if the operation was not abandoned, drops `output` otherwise,
    /// releases the [`ServerPermit`], and wakes the caller.
    pub fn finish(mut self, output: T) {
        let should_wake = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if st.abandoned || self.cancel.is_cancelled() {
                drop(st);
                drop(output);
                false
            } else {
                st.result = Some(output);
                true
            }
        };
        // Release the per-server permit BEFORE waking so waiting callers see the freed slot.
        drop(self.permit.take());
        let wake = self.wake.take();
        if (should_wake || self.had_remote_slot)
            && let Some(wake) = wake
        {
            wake();
        }
    }

    /// Ends the worker without producing a result (e.g. after cancellation), releasing the
    /// [`ServerPermit`] and waking if a remote slot was freed.
    pub fn abort(mut self) {
        drop(self.permit.take());
        let wake = self.wake.take();
        if self.had_remote_slot
            && let Some(wake) = wake
        {
            wake();
        }
    }
}

impl<T> Drop for OpWorker<T> {
    fn drop(&mut self) {
        // Ensures permit release and remote-slot wake even if `work` panics and unwinds.
        if self.permit.take().is_some()
            && self.had_remote_slot
            && let Some(wake) = self.wake.take()
        {
            wake();
        }
    }
}

/// Caller-side handle to one bounded blocking operation with a deadline and generation.
pub struct PendingOp<T> {
    location: Location,
    kind: OpKind,
    generation: OpGeneration,
    started_at: Instant,
    deadline_at: Instant,
    reachability: ReachabilityCache,
    permit_handle: PermitHandle,
    cancel: CancelSignal,
    shared: Arc<Mutex<OpShared<T>>>,
    finished: bool,
}

impl<T> PendingOp<T> {
    /// Returns the operation's target location.
    pub fn location(&self) -> &Location {
        &self.location
    }

    /// Returns the operation's kind.
    pub fn kind(&self) -> OpKind {
        self.kind
    }

    /// Returns the generation tag assigned to this operation.
    pub fn generation(&self) -> OpGeneration {
        self.generation
    }

    /// Returns when the operation started.
    pub fn started_at(&self) -> Instant {
        self.started_at
    }

    /// Returns when the operation times out and is abandoned.
    pub fn deadline_at(&self) -> Instant {
        self.deadline_at
    }

    /// Returns `true` while the worker thread still holds its [`ServerPermit`] (including after
    /// abandonment if the worker has not yet returned).
    pub fn is_worker_in_flight(&self) -> bool {
        self.permit_handle.is_in_flight()
    }

    /// Returns `true` if this operation has already completed, timed out, or been abandoned.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Non-blocking poll at `now`.
    ///
    /// - If the worker completed and the op has not timed out, returns [`OpPoll::Completed`].
    /// - If `now >= deadline_at`, abandons the op (triggers `CancelSynchronousIo`, records a 30 s
    ///   unreachable window for remote hosts, keeps the server cap slot held until the worker
    ///   returns) and returns [`OpPoll::TimedOut`].
    pub fn poll(&mut self, now: Instant) -> OpPoll<T> {
        if self.finished {
            return OpPoll::Abandoned;
        }

        // Prefer delivering a ready result if the worker finished before the deadline.
        if now < self.deadline_at {
            let taken = {
                let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if st.abandoned { None } else { st.result.take() }
            };
            if let Some(value) = taken {
                self.finished = true;
                return OpPoll::Completed(value);
            }
            return OpPoll::Pending;
        }

        // Deadline reached: abandon even if a late result arrived right at the deadline.
        let cancel_outcome = self.abandon_inner();
        self.reachability
            .record_timeout_location(&self.location, now);
        OpPoll::TimedOut { cancel_outcome }
    }

    /// Explicitly abandons and cancels this operation without blocking or joining its worker.
    ///
    /// Does not mark the host unreachable (use timeout or network error for that). The worker's
    /// slot stays counted against the server cap until the worker actually returns.
    pub fn abandon(&mut self) -> CancelIoOutcome {
        if self.finished {
            return CancelIoOutcome::NotPending;
        }
        self.abandon_inner()
    }

    fn abandon_inner(&mut self) -> CancelIoOutcome {
        self.finished = true;
        self.permit_handle.mark_abandoned();
        let dropped = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.abandoned = true;
            st.result.take()
        };
        drop(dropped);
        self.cancel.cancel()
    }
}

impl<T> PendingOp<io::Result<T>> {
    /// Polls an `io::Result<T>` operation at `now` and updates [`ReachabilityCache`]:
    /// - `Ok(_)` clears any unreachable mark for the host.
    /// - `Err(err)` with a timeout or network-unreachable code marks the host unreachable for 30 s.
    pub fn poll_io(&mut self, now: Instant) -> OpPoll<io::Result<T>> {
        let outcome = self.poll(now);
        if let OpPoll::Completed(ref result) = outcome {
            match result {
                Ok(_) => self
                    .reachability
                    .record_reachable_location(&self.location, now),
                Err(err) if listing::is_timeout_or_unreachable_io(err) => {
                    self.reachability
                        .record_timeout_location(&self.location, now);
                }
                Err(_) => {}
            }
        }
        outcome
    }
}

impl<T> Drop for PendingOp<T> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.abandon_inner();
        }
    }
}

/// Outcome of polling an [`OpSlot`] at `now`.
#[derive(Debug, PartialEq, Eq)]
pub enum SlotPoll<T> {
    /// No operation is in flight.
    Idle,
    /// The current generation is still running.
    Pending,
    /// The current generation completed with `(generation, value)`.
    Ready(OpGeneration, T),
    /// The current generation passed its deadline and was abandoned.
    TimedOut {
        generation: OpGeneration,
        cancel_outcome: CancelIoOutcome,
    },
}

/// Single-lane generation-filtered slot for a UI consumer (e.g. address-bar completion or
/// path stat probe) that keeps at most one active [`PendingOp`] and drops stale work by generation.
pub struct OpSlot<T> {
    generation: OpGeneration,
    active: Option<PendingOp<T>>,
    dropped_stale: usize,
}

impl<T> Default for OpSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> OpSlot<T> {
    /// Creates an idle slot at generation 0.
    pub fn new() -> Self {
        Self {
            generation: OpGeneration::new(0),
            active: None,
            dropped_stale: 0,
        }
    }

    /// Returns the current generation number.
    pub fn generation(&self) -> OpGeneration {
        self.generation
    }

    /// Returns `true` if an operation is currently in flight.
    pub fn is_pending(&self) -> bool {
        self.active.is_some()
    }

    /// Returns the deadline of the active operation, if any.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.active.as_ref().map(PendingOp::deadline_at)
    }

    /// Number of stale completions dropped due to generation mismatch.
    pub fn dropped_stale(&self) -> usize {
        self.dropped_stale
    }

    /// Abandons any active operation and bumps the generation without starting new work.
    pub fn cancel(&mut self) -> CancelIoOutcome {
        self.generation = self.generation.next();
        if let Some(mut op) = self.active.take() {
            op.abandon()
        } else {
            CancelIoOutcome::NotPending
        }
    }

    /// Prepares a new generation-tagged operation without spawning a thread (for headless tests
    /// or custom executors), abandoning any prior in-flight operation in this slot.
    pub fn prepare(
        &mut self,
        net: &NetServices,
        location: Location,
        kind: OpKind,
        deadline: Option<Duration>,
        now: Instant,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<(OpGeneration, OpWorker<T>), StartOpError> {
        let _ = self.cancel();
        let generation = self.generation;
        let (pending, worker) = net.prepare_op(location, kind, generation, deadline, now, wake)?;
        self.active = Some(pending);
        Ok((generation, worker))
    }

    /// Starts a new generation-tagged blocking operation on a worker thread, abandoning any
    /// prior in-flight operation in this slot.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        net: &NetServices,
        location: Location,
        kind: OpKind,
        deadline: Option<Duration>,
        now: Instant,
        wake: impl Fn() + Send + Sync + 'static,
        work: impl FnOnce(&CancelSignal) -> T + Send + 'static,
    ) -> Result<OpGeneration, StartOpError>
    where
        T: Send + 'static,
    {
        let _ = self.cancel();
        let generation = self.generation;
        let pending = net.start_op(location, kind, generation, deadline, now, wake, work)?;
        self.active = Some(pending);
        Ok(generation)
    }

    /// Polls the active operation at `now`, dropping any stale completion whose generation
    /// does not match [`Self::generation`].
    pub fn poll(&mut self, now: Instant) -> SlotPoll<T> {
        let Some(op) = self.active.as_mut() else {
            return SlotPoll::Idle;
        };
        let op_gen = op.generation();
        match op.poll(now) {
            OpPoll::Pending => SlotPoll::Pending,
            OpPoll::Completed(value) => {
                self.active = None;
                if op_gen != self.generation {
                    self.dropped_stale += 1;
                    drop(value);
                    SlotPoll::Idle
                } else {
                    SlotPoll::Ready(op_gen, value)
                }
            }
            OpPoll::TimedOut { cancel_outcome } => {
                self.active = None;
                SlotPoll::TimedOut {
                    generation: op_gen,
                    cancel_outcome,
                }
            }
            OpPoll::Abandoned => {
                self.active = None;
                SlotPoll::Idle
            }
        }
    }
}

impl<T> OpSlot<io::Result<T>> {
    /// Polls an `io::Result<T>` operation at `now` and updates [`ReachabilityCache`] on completion.
    pub fn poll_io(&mut self, now: Instant) -> SlotPoll<io::Result<T>> {
        let Some(op) = self.active.as_mut() else {
            return SlotPoll::Idle;
        };
        let op_gen = op.generation();
        match op.poll_io(now) {
            OpPoll::Pending => SlotPoll::Pending,
            OpPoll::Completed(value) => {
                self.active = None;
                if op_gen != self.generation {
                    self.dropped_stale += 1;
                    drop(value);
                    SlotPoll::Idle
                } else {
                    SlotPoll::Ready(op_gen, value)
                }
            }
            OpPoll::TimedOut { cancel_outcome } => {
                self.active = None;
                SlotPoll::TimedOut {
                    generation: op_gen,
                    cancel_outcome,
                }
            }
            OpPoll::Abandoned => {
                self.active = None;
                SlotPoll::Idle
            }
        }
    }
}

/// Process-owned bundle of network reachability cache, per-server concurrency limiter,
/// deadlines, and platform synchronous I/O canceller.
///
/// Stored once in [`crate::state::SharedCaches::net`] and cloned cheaply into every pane,
/// window, sidebar, and completion consumer. Creating a [`NetServices`] does zero I/O,
/// zero OS calls, and spawns zero threads (safe before PLAN §1's `first_frame`).
#[derive(Clone)]
pub struct NetServices {
    reachability: ReachabilityCache,
    limiter: ServerLimiter,
    canceller: Arc<dyn SyncIoCanceller>,
}

impl fmt::Debug for NetServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetServices")
            .field("reachability", &self.reachability)
            .field("limiter", &self.limiter)
            .finish()
    }
}

impl Default for NetServices {
    fn default() -> Self {
        Self::new(
            NetConfig::default(),
            Arc::new(UncOnlyClassifier),
            Arc::new(NoopSyncIoCanceller),
        )
    }
}

impl NetServices {
    /// Builds a [`NetServices`] with custom config, drive classifier, and platform I/O canceller.
    pub fn new(
        config: NetConfig,
        classifier: Arc<dyn DriveClassifier>,
        canceller: Arc<dyn SyncIoCanceller>,
    ) -> Self {
        Self {
            reachability: ReachabilityCache::with_ttl(classifier, config.unreachable_ttl),
            limiter: ServerLimiter::new(config),
            canceller,
        }
    }

    /// Convenience constructor with default config and a custom [`SyncIoCanceller`]
    /// (e.g. `mdfile_win::WinSyncIoCanceller`).
    pub fn with_canceller(canceller: Arc<dyn SyncIoCanceller>) -> Self {
        Self::new(NetConfig::default(), Arc::new(UncOnlyClassifier), canceller)
    }

    /// Convenience constructor with default config and a custom [`DriveClassifier`]
    /// (e.g. [`MappedDriveTable`] fed by M1 task 10's volumes).
    pub fn with_classifier(classifier: Arc<dyn DriveClassifier>) -> Self {
        Self::new(
            NetConfig::default(),
            classifier,
            Arc::new(NoopSyncIoCanceller),
        )
    }

    /// Returns the process-wide [`ReachabilityCache`].
    pub fn reachability(&self) -> &ReachabilityCache {
        &self.reachability
    }

    /// Returns the process-wide [`ServerLimiter`].
    pub fn limiter(&self) -> &ServerLimiter {
        &self.limiter
    }

    /// Returns the injected [`SyncIoCanceller`].
    pub fn canceller(&self) -> &Arc<dyn SyncIoCanceller> {
        &self.canceller
    }

    /// Returns the active [`NetConfig`].
    pub fn config(&self) -> NetConfig {
        self.limiter.config()
    }

    /// Checks reachability at `now` and acquires a concurrency permit for `(location, kind)`.
    pub fn acquire(
        &self,
        location: &Location,
        kind: OpKind,
        now: Instant,
    ) -> Result<(ServerPermit, PermitHandle), StartOpError> {
        let server = self.reachability.server_key(location);
        if let Some(ref key) = server
            && let Some(entry) = self.reachability.check_server(key, now)
        {
            return Err(StartOpError::Unreachable(entry));
        }
        self.limiter
            .try_acquire(server, kind)
            .map_err(StartOpError::Busy)
    }

    /// Prepares a bounded operation without spawning a thread (used both by [`Self::start_op`]
    /// and by headless tests with fake blocking operations).
    pub fn prepare_op<T>(
        &self,
        location: Location,
        kind: OpKind,
        generation: OpGeneration,
        deadline: Option<Duration>,
        now: Instant,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<(PendingOp<T>, OpWorker<T>), StartOpError> {
        let had_remote_slot = self.reachability.server_key(&location).is_some();
        let (permit, permit_handle) = self.acquire(&location, kind, now)?;
        let config = self.config();
        let timeout = deadline.unwrap_or_else(|| kind.default_deadline(&config));
        let deadline_at = now.checked_add(timeout).unwrap_or(now);

        let cancel = CancelSignal::new();
        let shared = Arc::new(Mutex::new(OpShared {
            abandoned: false,
            result: None,
        }));

        let pending = PendingOp {
            location,
            kind,
            generation,
            started_at: now,
            deadline_at,
            reachability: self.reachability.clone(),
            permit_handle,
            cancel: cancel.clone(),
            shared: Arc::clone(&shared),
            finished: false,
        };
        let worker = OpWorker {
            permit: Some(permit),
            cancel,
            shared,
            wake,
            had_remote_slot,
        };
        Ok((pending, worker))
    }

    /// Starts a bounded blocking operation on a dedicated worker thread guarded by the
    /// reachability cache, per-server/lane concurrency cap, deadline, and [`SyncIoCanceller`].
    #[allow(clippy::too_many_arguments)]
    pub fn start_op<T: Send + 'static>(
        &self,
        location: Location,
        kind: OpKind,
        generation: OpGeneration,
        deadline: Option<Duration>,
        now: Instant,
        wake: impl Fn() + Send + Sync + 'static,
        work: impl FnOnce(&CancelSignal) -> T + Send + 'static,
    ) -> Result<PendingOp<T>, StartOpError> {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (pending, worker) =
            self.prepare_op(location, kind, generation, deadline, now, Some(wake))?;
        let canceller = Arc::clone(&self.canceller);
        thread::Builder::new()
            .name("mdfile-net-op".into())
            .spawn(move || {
                worker.run_with_canceller(&*canceller, work);
            })
            .map_err(StartOpError::Spawn)?;
        Ok(pending)
    }
}
