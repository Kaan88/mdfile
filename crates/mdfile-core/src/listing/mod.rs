//! A pane's folder listing over `dirlist` + `dirwatch` with deterministic load stages.
//!
//! [`PaneListing`] is a headless state machine driven by an explicit `now: Instant`
//! argument — it never reads the system clock and never performs disk I/O directly.
//! All filesystem reads and watches sit behind [`FolderReader`] and [`FolderWatcher`],
//! with [`real::RealFolderReader`] and [`real::RealFolderWatcher`] providing the thin
//! production adapters over `mdshared_app::dirlist::CompactRead` and
//! `mdshared_app::dirwatch::DirWatcher`.
//!
//! # Load stages (PLAN §3.10)
//!
//! - `0..150 ms` ([`LoadStage::Quiet`]): keep the previous listing visible with no
//!   progress indicator.
//! - `150 ms..2 s` ([`LoadStage::ProgressLine`]): clear the previous listing and show
//!   the thin progress line when no usable rows have arrived yet.
//! - `2 s..15 s` ([`LoadStage::Connecting`]): show `"Connecting to <path>…"` with Cancel.
//! - First usable batch (at least one visible row after hidden/filter rules): switch to
//!   [`PanePhase::Streaming`] immediately and append batches in folder order.
//!   During a scan view changes are deferred until completion.
//! - `Complete`: swap in a worker-prepared snapshot. [`ListingUpdate`] carries
//!   lazy mappings from both streamed and committed rows. View changes reuse the
//!   compact store. Dropping obsolete buffers hands them to toolkit disposal.
//! - Watch reports invalidate the snapshot. Refresh in the background with the
//!   native watch still active; fold changes during a read into one follow-up.
//! - Failure or `15 s` timeout: abandon/cancel the read, notify [`Reachability`] on
//!   timeout or network-unreachable I/O errors, and enter [`PanePhase::Failed`].
//! - Remote watcher loss or network-class watcher registration failure while
//!   [`PanePhase::Ready`]: keep the last listing in [`PanePhase::Disconnected`] (dimmed
//!   and dated, with Retry). Outstanding watcher registrations (including abandoned
//!   attempts whose worker has not yet returned) are capped per remote server at
//!   [`MAX_PENDING_WATCHES_PER_SERVER`].

pub mod real;

#[cfg(test)]
mod tests;

use crate::location::{FolderPath, Location, PathRoot};
use mdshared_app::dirlist::{
    BatchOptions, CompactBatches, CompactListing, CompactPart, ReadId, ViewJob,
};
pub use mdshared_app::dirlist::{Column, CompactEntry, CompactView, Sort};
mod rows;
use rows::StreamBuffer;
pub use rows::{Remap, Snapshot};

mod touched;
pub use touched::Touched;
mod views;
use mdshared_app::dirwatch::Signal;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Delay before showing the thin progress line when no usable batch has arrived (PLAN §3.10).
pub const PROGRESS_LINE_AFTER: Duration = Duration::from_millis(150);

/// Delay before showing the "Connecting to … · Cancel" stage (PLAN §3.10).
pub const CONNECTING_AFTER: Duration = Duration::from_secs(2);

/// Deadline after which an unfinished read is abandoned and transitions to an error page (PLAN §3.10).
pub const TIMEOUT_AFTER: Duration = Duration::from_secs(15);

/// Deadline for a background watcher registration attempt before abandoning it.
pub const WATCH_START_TIMEOUT: Duration = Duration::from_secs(15);

/// Delay before automatically retrying a failed watcher registration.
pub const WATCH_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Delay between re-checking a busy per-server watcher registration slot when deferred.
pub const WATCH_SLOT_POLL_DELAY: Duration = Duration::from_secs(1);

/// Maximum total watcher registration attempts (initial + retries) before surfacing permanent failure.
pub const MAX_WATCH_START_ATTEMPTS: u32 = 3;

/// Maximum concurrent in-flight watcher registrations per remote server (including
/// abandoned registrations whose worker thread has not yet returned).
pub const MAX_PENDING_WATCHES_PER_SERVER: usize = 1;

/// Monotonic identifier assigned to each navigation, refresh, retry, or cancel of a pane.
///
/// Events from any older generation are dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(u64);

impl Generation {
    /// Numeric value of this generation (`0` before the first navigation).
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Identifier of an in-flight folder read, mapped to a [`Generation`] by [`PaneListing`].
///
/// Mirrors [`mdshared_app::dirlist::ReadId`] via [`From<ReadId>`] so headless tests can
/// construct read IDs without spawning a real `CompactRead`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReaderId(u64);

impl ReaderId {
    /// Constructs a [`ReaderId`] from a raw non-zero value (for adapters and tests).
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// The numeric value of this identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// One completed folder read. Views of the same read keep its `serial`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scan {
    /// Increases with every read this pane installs, within and across generations.
    pub serial: u64,
    /// When the read was admitted, never later than its first directory query.
    pub started: Instant,
    /// The wall clock at that moment, for comparison with file times. Read then,
    /// not derived later, so a clock that steps in between cannot move it.
    pub wall: SystemTime,
}

impl From<ReadId> for ReaderId {
    fn from(id: ReadId) -> Self {
        Self(id.get())
    }
}

/// Incremental update delivered by a [`ReadHandle`].
///
/// Compact parts arrive in folder order; completion owns the prepared result.
pub enum ReaderEvent {
    Batch {
        id: ReaderId,
        entries: CompactPart,
    },
    #[cfg(test)]
    FixtureBatch {
        id: ReaderId,
        entries: Vec<mdshared_app::dirlist::Entry>,
    },
    Error {
        id: ReaderId,
        error: io::Error,
    },
    Complete {
        id: ReaderId,
        result: io::Result<Snapshot>,
    },
}

impl ReaderEvent {
    /// The [`ReaderId`] of the read that produced this event.
    pub fn id(&self) -> ReaderId {
        match self {
            #[cfg(test)]
            Self::FixtureBatch { id, .. } => *id,
            Self::Batch { id, .. } | Self::Error { id, .. } | Self::Complete { id, .. } => *id,
        }
    }
}

/// Handle to one in-flight folder read.
pub trait ReadHandle {
    /// Unique identifier for this read, repeated on every [`ReaderEvent`] it emits.
    fn id(&self) -> ReaderId;

    /// Drains any streamed batches, errors, and the final [`ReaderEvent::Complete`].
    fn take_events(&mut self) -> Vec<ReaderEvent>;

    /// Cancels and abandons the read without blocking.
    fn cancel(&mut self);
}

/// Factory for starting background folder reads.
pub trait FolderReader {
    type Read: ReadHandle;

    /// Starts streaming entries from `path` using `options`.
    fn start_read(
        &mut self,
        path: &FolderPath,
        options: BatchOptions,
        view: CompactView,
    ) -> io::Result<Self::Read>;

    /// The callback must signal the event loop without waiting for it.
    fn prepare(&self, rows: &Snapshot, view: CompactView) -> io::Result<ViewJob>;
}

/// Options passed when starting a folder watch.
#[derive(Clone, Debug)]
pub struct WatchOptions {
    /// Remote server key used to bound concurrent/stuck registrations per server, or `None`
    /// for local folders.
    pub remote_key: Option<String>,
}

/// Handle to an active, already-registered folder watcher.
pub trait WatchHandle {
    /// Native changes only. Compact reconciliation is scheduled by the pane.
    fn take(&mut self) -> Vec<Signal>;
}

/// Outcome of polling an asynchronous background watcher registration.
pub enum WatchStart<W> {
    /// Registration is still running off the UI thread.
    Pending,
    /// Registration succeeded and the watcher is live.
    Ready(W),
    /// Registration failed with an I/O error.
    Failed(io::Error),
}

/// Handle to a background watcher registration in flight.
pub trait PendingWatch {
    type Watch: WatchHandle;

    /// Non-blocking poll for whether background registration has finished.
    fn poll_ready(&mut self) -> WatchStart<Self::Watch>;

    /// Returns `true` while the background registration worker is still running,
    /// including after [`Self::cancel`] if the underlying OS registration call has
    /// not yet returned.
    fn is_in_flight(&self) -> bool;

    /// Cancels/abandons the pending registration without blocking.
    /// If the worker finishes later, it must drop the resulting watcher.
    fn cancel(&mut self);
}

/// Outcome of initiating a background folder watcher registration.
pub enum WatchInit<P> {
    /// Background registration started on a worker thread.
    Started(P),
    /// Deferred because another registration for the same remote server is already in
    /// flight ([`MAX_PENDING_WATCHES_PER_SERVER`]). Does not count as a failed attempt.
    ServerBusy,
}

/// Factory for starting background folder watcher registrations without blocking the UI thread.
///
/// Panes in the same process must share clones of one [`real::RealFolderWatcher`] so the
/// per-server registration cap applies across panes.
pub trait FolderWatcher {
    type Watch: WatchHandle;
    type Pending: PendingWatch<Watch = Self::Watch>;

    /// Initiates watcher registration for `path` off the calling thread.
    ///
    /// Returns [`Ok(WatchInit::ServerBusy)`] without spawning a thread when another
    /// registration for `options.remote_key` is already in flight. Must return
    /// immediately without touching the filesystem or blocking on OS registration.
    fn start_watch(
        &mut self,
        path: &FolderPath,
        options: WatchOptions,
    ) -> io::Result<WatchInit<Self::Pending>>;
}

/// Seam for network classification and reachability caching (M1 tasks 9–10).
///
/// Checked before starting reads and watcher retries, queried for whether a location is
/// remote (including mapped network drives such as `Z:\Media` in addition to UNC paths)
/// and its server key for per-server caps, and notified when reads or watches succeed
/// or fail with timeouts / network errors.
pub trait Reachability {
    /// Returns `true` if `location` is backed by a remote/network share, including
    /// mapped network drives (not only UNC paths).
    ///
    /// Defaults to [`Location::is_network`] (UNC only). Callers inject a volume/network
    /// classifier without synchronous drive queries inside [`PaneListing`].
    fn is_remote(&self, location: &Location) -> bool {
        location.is_network()
    }

    /// Returns the per-server key used to bound in-flight watcher registrations for
    /// remote locations, or `None` for local locations.
    ///
    /// Defaults to `"unc:<lowercase-server>"` for UNC roots and `"drive:<LETTER>"` for
    /// drive roots where [`Self::is_remote`] is `true`. Task 9/10 can override this to
    /// map a network drive letter to its underlying UNC server key.
    fn remote_key(&self, location: &Location) -> Option<String> {
        if !self.is_remote(location) {
            return None;
        }
        match location.as_folder().map(FolderPath::root) {
            Some(PathRoot::Unc { server, .. }) => {
                Some(format!("unc:{}", server.to_ascii_lowercase()))
            }
            Some(PathRoot::Drive(letter)) => Some(format!("drive:{letter}")),
            _ => Some(location.display_path()),
        }
    }

    /// Returns `Some(reason)` if `location` is currently known to be unreachable at `now`.
    fn check(&self, location: &Location, now: Instant) -> Option<String>;

    /// Captures a monotonic token/epoch for `location`'s server when an operation is admitted,
    /// so later successes from older in-flight operations cannot clear a newer unreachable mark.
    fn admission_token(&self, location: &Location) -> u64 {
        let _ = location;
        0
    }

    /// Records that `location` responded at `now`.
    fn record_reachable(&mut self, location: &Location, now: Instant) {
        let _ = (location, now);
    }

    /// Records that an operation admitted at `(admitted_at, admission_token)` for `location`
    /// succeeded at `now`.
    ///
    /// Implementations maintaining a 30 s unreachable window must ignore successes from
    /// operations admitted before the active unreachable mark was recorded.
    fn record_reachable_since(
        &mut self,
        location: &Location,
        admitted_at: Instant,
        admission_token: u64,
        now: Instant,
    ) {
        let _ = (admitted_at, admission_token);
        self.record_reachable(location, now);
    }

    /// Records that `location` timed out or failed as unreachable at `now`.
    fn record_timeout(&mut self, location: &Location, now: Instant) {
        let _ = (location, now);
    }

    /// A late completion belongs to the mapping at admission, even after a remap.
    fn timeout_for(&mut self, location: &Location, _server: Option<&str>, now: Instant) {
        self.record_timeout(location, now);
    }

    fn reachable_for(
        &mut self,
        location: &Location,
        _server: Option<&str>,
        at: Instant,
        token: u64,
        now: Instant,
    ) {
        self.record_reachable_since(location, at, token, now);
    }
}

/// Default reachability implementation that classifies only UNC paths as remote
/// and never short-circuits reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlwaysReachable;

impl Reachability for AlwaysReachable {
    fn check(&self, _location: &Location, _now: Instant) -> Option<String> {
        None
    }
}

/// Live-watch state for a [`PanePhase::Ready`] listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchStatus {
    /// No watch is active (pane is not [`PanePhase::Ready`]).
    Inactive,
    /// Deferred waiting for another in-flight registration on the same remote server to
    /// finish before starting this pane's registration.
    ///
    /// Slot contention does not consume the retry budget (`next_attempt` is unchanged);
    /// [`PaneListing::poll`] retries as soon as the slot frees and [`PaneListing::tick`]
    /// re-checks at `next_check_at`.
    WaitingForSlot {
        next_attempt: u32,
        next_check_at: Instant,
    },
    /// Watcher registration is running off the UI thread.
    Pending { attempt: u32, started_at: Instant },
    /// Watcher is registered and delivering live changes.
    Active,
    /// Watcher registration failed after a real start error or local timeout.
    ///
    /// When `next_retry_at` is `Some`, [`PaneListing::poll`] / [`PaneListing::tick`]
    /// will automatically retry (checking [`Reachability::check`] and the per-server cap)
    /// up to [`MAX_WATCH_START_ATTEMPTS`] times. Once exhausted, `next_retry_at` is `None`
    /// so the UI can surface that live updates are unavailable (manual refresh still works).
    Failed {
        reason: String,
        attempts: u32,
        next_retry_at: Option<Instant>,
    },
}

/// Sub-stage of [`PanePhase::Loading`] before the first usable batch arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStage {
    /// `0..150 ms`: keep previous content visible with no progress indicator.
    Quiet,
    /// `150 ms..2 s`: previous content is cleared and the thin progress line is shown.
    ProgressLine,
    /// `2 s..15 s`: show `"Connecting to <location>…"` with Cancel.
    Connecting,
}

/// Classification of a folder load failure for the error page (PLAN §3.10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListingErrorKind {
    /// The path may now name another device. Never retry on activation.
    DriveChanged,
    NotFound,
    PermissionDenied,
    TimedOut,
    Unreachable,
    /// Per-server or worker-lane concurrency cap is full (failed fast without spawning).
    Busy,
    Io,
}

/// Error page state shown when a folder cannot be opened or times out (PLAN §3.10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListingError {
    pub location: Location,
    pub kind: ListingErrorKind,
    /// Plain-language sentence describing the failure.
    pub summary: String,
    /// Underlying OS/system error message shown in small type, if available.
    pub system_message: Option<String>,
    /// The negative cache rejected this visit before a read started.
    pub cached_failure: bool,
    /// Whether the error page should offer "Open Network settings".
    pub offer_network_settings: bool,
    /// Whether the error page should offer "Open in Explorer" (access denied).
    pub offer_open_in_explorer: bool,
}

impl ListingError {
    /// Builds an error page state from an OS I/O error (inspecting wrapped inner errors).
    pub fn from_io(location: Location, err: &io::Error, is_remote: bool) -> Self {
        let display = location.display_path();
        let (kind, summary, offer_network_settings, offer_open_in_explorer) =
            if crate::net::is_server_busy_io_error(err) {
                (
                    ListingErrorKind::Busy,
                    format!("{display} is busy waiting for earlier requests to finish."),
                    true,
                    false,
                )
            } else if is_timeout_io_error(err) {
                (
                    ListingErrorKind::TimedOut,
                    format!("Timed out waiting for {display}."),
                    true,
                    false,
                )
            } else if is_network_unreachable_io_error(err) {
                (
                    ListingErrorKind::Unreachable,
                    format!("Couldn't reach {display}."),
                    true,
                    false,
                )
            } else {
                match effective_io_kind(err) {
                    io::ErrorKind::WouldBlock => (
                        ListingErrorKind::Busy,
                        "Listing resources are busy. Try again.".into(),
                        false,
                        false,
                    ),
                    io::ErrorKind::NotFound => (
                        ListingErrorKind::NotFound,
                        format!("Couldn't find {display}."),
                        is_remote,
                        false,
                    ),
                    io::ErrorKind::PermissionDenied => (
                        ListingErrorKind::PermissionDenied,
                        format!("You don't have permission to open {display}."),
                        false,
                        true,
                    ),
                    _ => (
                        ListingErrorKind::Io,
                        format!("Couldn't open {display}."),
                        is_remote,
                        false,
                    ),
                }
            };
        Self {
            location,
            kind,
            summary,
            system_message: Some(err.to_string()),
            cached_failure: false,
            offer_network_settings,
            offer_open_in_explorer,
        }
    }

    /// Builds an error page state for the 15 s read timeout.
    pub fn timed_out(location: Location) -> Self {
        let display = location.display_path();
        Self {
            location,
            kind: ListingErrorKind::TimedOut,
            summary: format!("Timed out waiting for {display}."),
            system_message: None,
            cached_failure: false,
            offer_network_settings: true,
            offer_open_in_explorer: false,
        }
    }

    /// Builds an error page state when [`Reachability::check`] short-circuits a read.
    pub fn unreachable(location: Location, reason: String) -> Self {
        let display = location.display_path();
        Self {
            location,
            kind: ListingErrorKind::Unreachable,
            summary: format!("Couldn't reach {display}."),
            system_message: Some(reason),
            cached_failure: true,
            offer_network_settings: true,
            offer_open_in_explorer: false,
        }
    }

    fn unexpected_stop(location: Location) -> Self {
        let display = location.display_path();
        Self {
            location,
            kind: ListingErrorKind::Io,
            summary: format!("Couldn't finish reading {display}."),
            system_message: Some("The background folder read stopped unexpectedly.".to_string()),
            cached_failure: false,
            offer_network_settings: false,
            offer_open_in_explorer: false,
        }
    }
}

fn is_network_unreachable_kind(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    )
}

#[cfg(windows)]
fn is_windows_timeout_code(code: i32) -> bool {
    matches!(
        code,
        121     // ERROR_SEM_TIMEOUT
        | 10060 // WSAETIMEDOUT
    )
}

#[cfg(not(windows))]
fn is_windows_timeout_code(_code: i32) -> bool {
    false
}

#[cfg(windows)]
fn is_windows_network_error_code(code: i32) -> bool {
    matches!(
        code,
        53      // ERROR_BAD_NETPATH
        | 55    // ERROR_DEV_NOT_EXIST
        | 59    // ERROR_UNEXP_NET_ERR
        | 64    // ERROR_NETNAME_DELETED
        | 67    // ERROR_BAD_NET_NAME
        | 1203  // ERROR_NO_NET_OR_BAD_PATH
        | 1222  // ERROR_NO_NETWORK
        | 1225  // ERROR_CONNECTION_REFUSED
        | 1231  // ERROR_NETWORK_UNREACHABLE
        | 1232  // ERROR_HOST_UNREACHABLE
        | 1234  // ERROR_PORT_UNREACHABLE
        | 1236  // ERROR_CONNECTION_ABORTED
        | 10050 // WSAENETDOWN
        | 10051 // WSAENETUNREACH
        | 10052 // WSAENETRESET
        | 10053 // WSAECONNABORTED
        | 10054 // WSAECONNRESET
        | 10057 // WSAENOTCONN
        | 10061 // WSAECONNREFUSED
        | 10064 // WSAEHOSTDOWN
        | 10065 // WSAEHOSTUNREACH
    )
}

#[cfg(not(windows))]
fn is_windows_network_error_code(_code: i32) -> bool {
    false
}

/// Unwraps an inner `io::Error` directly or out of `notify::ErrorKind::Io`
/// (`notify 9.0.0` only implements deprecated `Error::cause`, not `Error::source`).
fn unwrap_inner_io<'a>(err: &'a (dyn std::error::Error + 'static)) -> Option<&'a io::Error> {
    if let Some(inner_io) = err.downcast_ref::<io::Error>() {
        return Some(inner_io);
    }
    if let Some(notify_err) = err.downcast_ref::<notify::Error>()
        && let notify::ErrorKind::Io(inner_io) = &notify_err.kind
    {
        return Some(inner_io);
    }
    None
}

/// Walks `err` and any inner `io::Error` reachable through `io::Error::get_ref`,
/// `notify::ErrorKind::Io`, and `std::error::Error::source` (for example `dirwatch`
/// wrapping `notify::Error::Io` inside `io::Error::other`).
fn matches_io_chain(err: &io::Error, pred: impl Fn(&io::Error) -> bool) -> bool {
    if pred(err) {
        return true;
    }
    let mut current: Option<&(dyn std::error::Error + 'static)> = err
        .get_ref()
        .map(|e| e as &(dyn std::error::Error + 'static));
    let mut depth = 0usize;
    while let Some(source) = current {
        if depth >= 16 {
            break;
        }
        depth += 1;
        if let Some(inner_io) = unwrap_inner_io(source) {
            if pred(inner_io) {
                return true;
            }
            if let Some(inner_ref) = inner_io.get_ref() {
                current = Some(inner_ref as &(dyn std::error::Error + 'static));
                continue;
            }
        }
        current = source.source();
    }
    false
}

fn effective_io_kind(err: &io::Error) -> io::ErrorKind {
    if err.kind() != io::ErrorKind::Other {
        return err.kind();
    }
    let mut current: Option<&(dyn std::error::Error + 'static)> = err
        .get_ref()
        .map(|e| e as &(dyn std::error::Error + 'static));
    let mut depth = 0usize;
    while let Some(source) = current {
        if depth >= 16 {
            break;
        }
        depth += 1;
        if let Some(inner_io) = unwrap_inner_io(source) {
            if inner_io.kind() != io::ErrorKind::Other {
                return inner_io.kind();
            }
            if let Some(inner_ref) = inner_io.get_ref() {
                current = Some(inner_ref as &(dyn std::error::Error + 'static));
                continue;
            }
        }
        current = source.source();
    }
    err.kind()
}

fn is_timeout_io_error(err: &io::Error) -> bool {
    matches_io_chain(err, |io_err| {
        io_err.kind() == io::ErrorKind::TimedOut
            || io_err.raw_os_error().is_some_and(is_windows_timeout_code)
    })
}

fn is_network_unreachable_io_error(err: &io::Error) -> bool {
    matches_io_chain(err, |io_err| {
        is_network_unreachable_kind(io_err.kind())
            || io_err
                .raw_os_error()
                .is_some_and(is_windows_network_error_code)
    })
}

pub fn is_timeout_or_unreachable_io(err: &io::Error) -> bool {
    is_timeout_io_error(err) || is_network_unreachable_io_error(err)
}

/// Current phase of a pane's listing state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanePhase {
    /// No location has been opened yet.
    Idle,
    /// Reading `target`; no usable (visible) rows have arrived yet.
    ///
    /// Previous content (if any) is displayed only during [`LoadStage::Quiet`] (`0..150 ms`)
    /// before provisional rows for `target` have been shown.
    Loading {
        target: Location,
        stage: LoadStage,
        started_at: Instant,
    },
    /// At least one usable (visible) row for `target` has arrived and is displayed in
    /// arrival order while waiting for the complete sorted listing.
    Streaming {
        target: Location,
        started_at: Instant,
        batches_received: usize,
        entries_streamed: usize,
    },
    /// Complete sorted listing is displayed and watched (asynchronously) for live changes.
    Ready { location: Location },
    /// A remote share dropped while shown (PLAN §3.10): keeps its last listing,
    /// dimmed and dated, with "Connection lost · Retry".
    Disconnected { location: Location, since: Instant },
    /// Opening the target failed or timed out at 15 s.
    Failed(ListingError),
}

impl PanePhase {
    /// Returns the `"Connecting to <path>…"` label during [`LoadStage::Connecting`].
    pub fn connecting_label(&self) -> Option<String> {
        match self {
            Self::Loading {
                target,
                stage: LoadStage::Connecting,
                ..
            } => Some(format!("Connecting to {}…", target.display_path())),
            _ => None,
        }
    }

    /// Returns `true` when the thin progress line should be shown:
    /// no usable rows arrived by 150 ms ([`LoadStage::ProgressLine`], PLAN §3.10).
    pub fn shows_progress_line(&self) -> bool {
        matches!(
            self,
            Self::Loading {
                stage: LoadStage::ProgressLine,
                ..
            }
        )
    }

    /// Returns `true` while a read is in flight ([`PanePhase::Loading`] or [`PanePhase::Streaming`]).
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. } | Self::Streaming { .. })
    }
}

/// Provisional and committed remaps have the same lazy interface.
pub type ProvisionalRemap = Remap;

/// Result of a state-machine step (`navigate`, `refresh`, `retry`, `cancel`, `poll`, `tick`).
///
/// # Which remap applies when
///
/// - **`provisional_remap` is `Some` (provisional → final):** the pane transitioned from
///   [`PanePhase::Streaming`] to [`PanePhase::Ready`] on this step. If the caller's active
///   selection or scroll anchor indexes into the displayed provisional rows, apply
///   `provisional_remap` (path-based from provisional rows to final sorted rows).
/// - **`remaps` (committed → final):** records edits to the committed [`Snapshot`]:
///   - During [`PanePhase::Ready`] view changes and live watcher refreshes,
///     apply `remaps` in order to the displayed rows.
///   - When a same-folder refresh or rescan completes directly from [`PanePhase::Loading`]
///     without entering `Streaming` (`provisional_remap` is `None`), apply `remaps` directly
///     to carry selection/scroll from the prior committed listing to the new sorted listing.
///   - When a same-folder refresh *did* enter `Streaming`, `remaps` still maps pre-refresh
///     committed rows → final rows (useful if the UI saved pre-refresh selection), while
///     `provisional_remap` maps the displayed provisional rows → final rows.
#[derive(Debug)]
pub struct ListingUpdate {
    /// Whether visible phase, watch status, or displayed rows changed.
    pub changed: bool,
    /// Row remaps produced on the committed [`Snapshot`], in application order.
    pub remaps: Vec<Remap>,
    /// Path-based remap from provisional streamed rows → final sorted rows when
    /// completing out of [`PanePhase::Streaming`]; `None` otherwise.
    pub provisional_remap: Option<ProvisionalRemap>,
    /// Next instant when [`PaneListing::tick`] or [`PaneListing::poll`] should be called
    /// to advance load-stage or watch timers, or `None` when no timer is active.
    pub next_deadline: Option<Instant>,
}

/// Preserved state of the content displayed prior to an in-flight navigation/refresh,
/// keeping its exact validity and phase so [`PaneListing::cancel`] never promotes
/// incomplete or disconnected content to [`PanePhase::Ready`].
enum PreviousContent {
    /// Complete listing held in `self.listing`.
    Ready {
        location: Location,
        reconnect_used: bool,
    },
    /// Last complete listing of a dropped remote share held in `self.listing`.
    Disconnected {
        location: Location,
        since: Instant,
        reconnect_at: Option<Instant>,
        reconnect_used: bool,
    },
    /// Partial streamed rows from an unfinished load (never valid as `Ready`).
    Incomplete {
        location: Location,
        stream: StreamBuffer,
        view: CompactView,
    },
}

impl PreviousContent {
    fn location(&self) -> &Location {
        match self {
            Self::Ready { location, .. }
            | Self::Disconnected { location, .. }
            | Self::Incomplete { location, .. } => location,
        }
    }
}

struct ActiveRead<H> {
    id: ReaderId,
    generation: Generation,
    target: Location,
    admitted_at: Instant,
    admitted_wall: SystemTime,
    admission_token: u64,
    server_key: Option<String>,
    handle: H,
    stream: StreamBuffer,
    batches_received: usize,
    view: CompactView,
    /// Background watcher refreshes never displace the visible rows with partial data.
    background: bool,
}

struct PendingWatchSlot<P> {
    generation: Generation,
    location: Location,
    server_key: Option<String>,
    attempt: u32,
    started_at: Instant,
    handle: P,
}

struct AbandonedWatch<P> {
    server_key: Option<String>,
    handle: P,
}

struct ActiveWatch<W> {
    generation: Generation,
    local: bool,
    handle: W,
    /// First successful background scan on this registration. No timer or
    /// share probe is needed to establish its age at the next disconnect.
    caught_up_at: Option<Instant>,
}

/// A pane's listing model combining `dirlist::CompactListing`, linear-time batch streaming,
/// non-blocking per-server-bounded `DirWatcher` registration, generation filtering,
/// and PLAN §3.10 load stages.
pub struct PaneListing<R, W, C = AlwaysReachable>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    reader: R,
    watcher: W,
    reachability: C,
    batch_options: BatchOptions,
    generation: Generation,
    phase: PanePhase,
    target_view: CompactView,
    committed_view: CompactView,
    scanned_at: Option<Instant>,
    scan: Option<Scan>,
    touched: Touched,
    listing: Option<Snapshot>,
    view_job: Option<ViewJob>,
    view_retry: Option<Instant>,
    view_attempts: u8,
    view_error: Option<io::Error>,
    reconcile_at: Option<Instant>,
    refresh_retry: Option<Instant>,
    reconnect_at: Option<Instant>,
    reconnect_used: bool,
    refresh_failures: u8,
    refresh_error: Option<ListingError>,
    /// One of many listings that somebody else schedules.
    managed: bool,
    /// A managed share listing wants a scan, not before this time.
    read_due: Option<Instant>,
    // Observation only: neither latch changes recovery or publication policy.
    had_item_error: bool,
    invalidated_or_replaced: bool,
    dirty: bool,
    previous: Option<PreviousContent>,
    active_read: Option<ActiveRead<R::Read>>,
    pending_watch: Option<PendingWatchSlot<W::Pending>>,
    /// Abandoned watch registrations whose worker threads have not yet returned, tracked
    /// across generations to enforce [`MAX_PENDING_WATCHES_PER_SERVER`].
    abandoned_watches: Vec<AbandonedWatch<W::Pending>>,
    active_watch: Option<ActiveWatch<W::Watch>>,
    watch_status: WatchStatus,
    dropped_stale_events: usize,
}

/// Read-only source for a suspended selection, never a committed listing.
pub struct StreamRows(StreamBuffer);

impl StreamRows {
    pub fn name(&self, index: usize) -> Option<&std::ffi::OsStr> {
        self.0.entry(index).map(|entry| entry.name)
    }

    pub fn path_at(&self, index: usize) -> Option<std::path::PathBuf> {
        self.0.path_at(index)
    }
}

impl<R, W> PaneListing<R, W, AlwaysReachable>
where
    R: FolderReader,
    W: FolderWatcher,
{
    /// Creates an idle pane listing with the default [`AlwaysReachable`] seam.
    pub fn new(reader: R, watcher: W) -> Self {
        Self::with_reachability(reader, watcher, AlwaysReachable)
    }
}

impl<R, W, C> PaneListing<R, W, C>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    /// Creates an idle pane listing with a caller-supplied [`Reachability`] implementation.
    pub fn with_reachability(reader: R, watcher: W, reachability: C) -> Self {
        Self {
            reader,
            watcher,
            reachability,
            batch_options: BatchOptions::new(),
            generation: Generation(0),
            phase: PanePhase::Idle,
            target_view: CompactView::default(),
            committed_view: CompactView::default(),
            scanned_at: None,
            scan: None,
            touched: Touched::default(),
            listing: None,
            view_job: None,
            view_retry: None,
            view_attempts: 0,
            view_error: None,
            reconcile_at: None,
            refresh_retry: None,
            reconnect_at: None,
            reconnect_used: false,
            refresh_failures: 0,
            refresh_error: None,
            managed: false,
            read_due: None,
            had_item_error: false,
            invalidated_or_replaced: false,
            dirty: false,
            previous: None,
            active_read: None,
            pending_watch: None,
            abandoned_watches: Vec::new(),
            active_watch: None,
            watch_status: WatchStatus::Inactive,
            dropped_stale_events: 0,
        }
    }

    /// Sets the [`BatchOptions`] used for subsequent streaming folder reads.
    pub fn set_batch_options(&mut self, options: BatchOptions) {
        self.batch_options = options;
    }

    /// Returns the current [`BatchOptions`].
    pub fn batch_options(&self) -> BatchOptions {
        self.batch_options
    }

    /// Returns the current generation number (`0` before the first navigation).
    pub fn generation(&self) -> Generation {
        self.generation
    }

    /// An in-generation reader reported an item error, even if it later succeeded.
    pub fn had_item_error(&self) -> bool {
        self.had_item_error
    }

    /// An invalidation or replacement of committed rows occurred in this generation.
    /// Remains true even if the refresh has already completed with the same row count.
    pub fn invalidated_or_replaced(&self) -> bool {
        self.invalidated_or_replaced
    }

    /// Returns the [`Generation`] mapped to `read_id` if it is the active read.
    pub fn generation_for_read(&self, read_id: ReaderId) -> Option<Generation> {
        self.active_read
            .as_ref()
            .filter(|read| read.id == read_id)
            .map(|read| read.generation)
    }

    /// Returns the [`ReaderId`] of the currently active read, if any.
    pub fn active_read_id(&self) -> Option<ReaderId> {
        self.active_read.as_ref().map(|read| read.id)
    }

    /// Returns the current live-watch status.
    pub fn watch_status(&self) -> &WatchStatus {
        &self.watch_status
    }

    /// Returns `true` when a live folder watcher is registered and active.
    pub fn is_watching(&self) -> bool {
        self.active_watch.is_some()
    }

    /// Check admission, not the current mapping. During renewal an old
    /// handle can still be draining while the new registration is pending.
    pub fn has_active_local_watch(&self) -> bool {
        self.watch_status == WatchStatus::Active
            && self
                .active_watch
                .as_ref()
                .is_some_and(|watch| watch.generation == self.generation && watch.local)
    }

    /// Returns the number of still-in-flight watcher registrations tracked for `server_key`
    /// (both active pending registration and abandoned registrations whose worker has not returned).
    pub fn in_flight_watches_for_server(&self, server_key: &str) -> usize {
        let active = usize::from(self.pending_watch.as_ref().is_some_and(|p| {
            p.server_key.as_deref() == Some(server_key) && p.handle.is_in_flight()
        }));
        let abandoned = self
            .abandoned_watches
            .iter()
            .filter(|w| w.server_key.as_deref() == Some(server_key) && w.handle.is_in_flight())
            .count();
        active + abandoned
    }

    /// Returns the number of stale read or watcher events dropped due to generation mismatch.
    pub fn dropped_stale_events(&self) -> usize {
        self.dropped_stale_events
    }

    /// Returns the current [`PanePhase`].
    pub fn phase(&self) -> &PanePhase {
        &self.phase
    }

    /// Returns `true` while previous content is kept visible during the `0..150 ms`
    /// [`LoadStage::Quiet`] window (and provisional rows for the new target have not
    /// yet been displayed).
    pub fn is_showing_previous(&self) -> bool {
        matches!(
            self.phase,
            PanePhase::Loading {
                stage: LoadStage::Quiet,
                ..
            }
        ) && self.previous.is_some()
    }

    /// Returns `true` when displayed rows come from the provisional arrival-order stream
    /// buffer (either during [`PanePhase::Streaming`], or during [`LoadStage::Quiet`] when
    /// keeping an incomplete previous stream).
    pub fn is_provisional(&self) -> bool {
        match &self.phase {
            PanePhase::Streaming { .. } => true,
            PanePhase::Loading { .. } if self.is_showing_previous() => {
                matches!(self.previous, Some(PreviousContent::Incomplete { .. }))
            }
            _ => false,
        }
    }

    /// Returns the location the pane is displaying or navigating toward.
    pub fn target_location(&self) -> Option<&Location> {
        match &self.phase {
            PanePhase::Idle => None,
            PanePhase::Loading { target, .. } | PanePhase::Streaming { target, .. } => Some(target),
            PanePhase::Ready { location } | PanePhase::Disconnected { location, .. } => {
                Some(location)
            }
            PanePhase::Failed(err) => Some(&err.location),
        }
    }

    /// Returns the location whose rows are currently displayed, or `None` when no
    /// content is displayed (`Idle`, `ProgressLine`, `Connecting`, `Failed`, or `Quiet`
    /// with no displayable prior content).
    pub fn content_location(&self) -> Option<&Location> {
        match &self.phase {
            PanePhase::Loading { .. } if self.is_showing_previous() => {
                self.previous.as_ref().map(PreviousContent::location)
            }
            PanePhase::Streaming { target, .. } => Some(target),
            PanePhase::Ready { location } | PanePhase::Disconnected { location, .. } => {
                Some(location)
            }
            PanePhase::Idle | PanePhase::Loading { .. } | PanePhase::Failed(_) => None,
        }
    }

    /// Only the displayed committed rows; never exposes a stale index under a stream.
    pub fn listing(&self) -> Option<&Snapshot> {
        if self.content_location().is_some() && !self.is_provisional() {
            self.listing.as_ref()
        } else {
            None
        }
    }

    fn stream(&self) -> Option<&StreamBuffer> {
        match &self.phase {
            PanePhase::Streaming { .. } => Some(&self.active_read.as_ref()?.stream),
            PanePhase::Loading { .. } if self.is_showing_previous() => match &self.previous {
                Some(PreviousContent::Incomplete { stream, .. }) => Some(stream),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn row_count(&self) -> usize {
        self.stream().map_or_else(
            || self.listing().map_or(0, Snapshot::len),
            StreamBuffer::len,
        )
    }

    pub fn is_empty(&self) -> bool {
        self.row_count() == 0
    }

    pub fn total_entries(&self) -> usize {
        self.stream().map_or_else(
            || self.listing().map_or(0, Snapshot::total),
            |s| s.parts.total(),
        )
    }

    pub fn row(&self, index: usize) -> Option<CompactEntry<'_>> {
        match self.stream() {
            Some(stream) => stream.entry(index),
            None => self.listing()?.entry(index),
        }
    }

    pub fn path_at(&self, index: usize) -> Option<PathBuf> {
        match self.stream() {
            Some(stream) => stream.path_at(index),
            None => self.listing()?.path_at(index),
        }
    }

    pub fn visible_entries(&self) -> impl ExactSizeIterator<Item = CompactEntry<'_>> {
        (0..self.row_count()).map(|row| self.row(row).expect("visible row"))
    }

    /// Returns a reference to the reader backend.
    pub fn reader(&self) -> &R {
        &self.reader
    }

    /// Returns a mutable reference to the reader backend.
    pub fn reader_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Returns a reference to the watcher backend.
    pub fn watcher(&self) -> &W {
        &self.watcher
    }

    /// Returns a mutable reference to the watcher backend.
    pub fn watcher_mut(&mut self) -> &mut W {
        &mut self.watcher
    }

    /// Returns a reference to the reachability seam.
    pub fn reachability(&self) -> &C {
        &self.reachability
    }

    /// Returns a mutable reference to the reachability seam.
    pub fn reachability_mut(&mut self) -> &mut C {
        &mut self.reachability
    }

    /// Returns the earliest instant when a load-stage or watch timer will fire, if any.
    pub fn next_deadline(&self) -> Option<Instant> {
        let load_deadline = match &self.phase {
            PanePhase::Loading {
                stage, started_at, ..
            } => {
                let offset = match stage {
                    LoadStage::Quiet => PROGRESS_LINE_AFTER,
                    LoadStage::ProgressLine => CONNECTING_AFTER,
                    LoadStage::Connecting => TIMEOUT_AFTER,
                };
                started_at.checked_add(offset)
            }
            PanePhase::Streaming { started_at, .. } => started_at.checked_add(TIMEOUT_AFTER),
            PanePhase::Idle
            | PanePhase::Ready { .. }
            | PanePhase::Disconnected { .. }
            | PanePhase::Failed(_) => None,
        };

        let watch_deadline = match &self.watch_status {
            WatchStatus::WaitingForSlot { next_check_at, .. } => Some(*next_check_at),
            WatchStatus::Pending { started_at, .. } => started_at.checked_add(WATCH_START_TIMEOUT),
            WatchStatus::Failed { next_retry_at, .. } => *next_retry_at,
            WatchStatus::Inactive | WatchStatus::Active => None,
        };

        [
            load_deadline,
            watch_deadline,
            self.view_retry,
            self.reconcile_at,
            self.refresh_retry,
            self.reconnect_at,
            self.active_read
                .as_ref()
                .filter(|r| r.background)
                .map(|r| r.admitted_at + TIMEOUT_AFTER),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Navigates the pane to `location`, starting a new generation and streaming read.
    ///
    /// Keeps the previous content visible during the initial `0..150 ms` quiet window
    /// until the first usable (visible) batch arrives or `150 ms` elapses.
    pub fn navigate(&mut self, location: Location, now: Instant) -> ListingUpdate {
        self.navigate_with_hidden(location, self.show_hidden(), now)
    }

    /// Apply after installing the classifier and before polling reads or watches.
    /// Return true when the current destination lost its selection identity.
    pub fn drives_changed(&mut self, update: &crate::sidebar::DriveUpdate, now: Instant) -> bool {
        if self
            .previous
            .as_ref()
            .is_some_and(|p| update.replaced(p.location()))
        {
            // A navigation to another drive still owns its own read. Only its
            // cancellation snapshot and quiet-interval rows have gone stale.
            self.previous = None;
            self.listing = None;
        }
        let Some(target) = self
            .target_location()
            .filter(|loc| update.replaced(loc))
            .cloned()
        else {
            return false;
        };
        if self.previous.is_none() {
            self.listing = None;
        }
        // A reveal granted to the retired generation must not carry over to
        // an identically named file on a replacement drive, even on later F5.
        self.target_view.show_hidden = false;
        if matches!(target.as_folder().map(FolderPath::root),Some(PathRoot::Drive(c)) if update.arrived(*c))
        {
            let previous = self.previous.take();
            self.start_generation(target, now, previous, false);
        } else {
            // Removal or ambiguous topology is not permission to open a new
            // mapping. Retire every source of results before returning to input.
            self.show_retired(target);
        }
        true
    }

    /// Also used when rebuilding an evicted tab. Present the same failed
    /// generation without admitting a read against the replacement volume.
    pub fn show_retired(&mut self, target: Location) {
        self.bump_generation();
        self.cancel_active_read();
        self.clear_watch();
        self.cancel_view();
        self.target_view.show_hidden = false;
        self.previous = None;
        self.listing = None;
        self.phase = PanePhase::Failed(ListingError {
            location: target,
            kind: ListingErrorKind::DriveChanged,
            summary: "Drive changed or disconnected. Press F5 to reopen.".into(),
            system_message: None,
            cached_failure: false,
            offer_network_settings: false,
            offer_open_in_explorer: false,
        });
    }

    /// Apply a visibility choice to the incoming generation only. During the quiet interval
    /// the previous rows keep their own visibility; cancelling restores that view unchanged.
    pub fn navigate_with_hidden(
        &mut self,
        location: Location,
        show_hidden: bool,
        now: Instant,
    ) -> ListingUpdate {
        let prev = self.capture_previous_content(now);
        self.start_generation(location, now, prev, show_hidden)
    }

    /// Refreshes the current target location with a new generation.
    ///
    /// The old index survives until completion for lazy selection and scroll remapping.
    pub fn refresh(&mut self, now: Instant) -> ListingUpdate {
        let Some(target) = self
            .target_location()
            .filter(|_| !self.drive_changed())
            .cloned()
        else {
            return ListingUpdate {
                changed: false,
                remaps: Vec::new(),
                provisional_remap: None,
                next_deadline: self.next_deadline(),
            };
        };
        self.navigate(target, now)
    }

    fn drive_changed(&self) -> bool {
        matches!(&self.phase, PanePhase::Failed(e) if e.kind == ListingErrorKind::DriveChanged)
    }

    /// Retry never implicitly opens a replacement. F5 uses `refresh_visible`.
    pub fn retry(&mut self, now: Instant) -> ListingUpdate {
        self.refresh(now)
    }

    /// Suspend a hidden tab without running Escape's rollback I/O. A foreground
    /// scan returns to Idle: the host owns its destination and must restart it
    /// when shown. Refreshes keep committed rows and resume on the next poll.
    pub fn suspend_reads(&mut self, now: Instant) -> bool {
        self.suspend_with_rows(now).is_some()
    }

    /// Move arrival-order rows out before cancellation so a caller can
    /// pack native names off-thread. The buffer has no reader or permit.
    pub fn suspend_with_rows(&mut self, now: Instant) -> Option<StreamRows> {
        if self.phase.is_loading() {
            let rows = self
                .active_read
                .as_mut()
                .map(|read| std::mem::take(&mut read.stream))
                .unwrap_or_default();
            self.cancel_active_read();
            self.clear_watch();
            self.cancel_view();
            self.bump_generation();
            self.phase = PanePhase::Idle;
            self.previous = None;
            self.listing = None;
            return Some(StreamRows(rows));
        }
        if self.active_read.is_some() {
            self.cancel_active_read();
            self.dirty = false;
            self.refresh_retry = Some(now);
        }
        // Hidden time must not be charged to a pending watch registration.
        if let Some(pending) = self.pending_watch.take() {
            let attempt = pending.attempt;
            self.abandon_pending_watch(pending);
            self.watch_status = WatchStatus::WaitingForSlot {
                next_attempt: attempt,
                next_check_at: now,
            };
        }
        None
    }

    /// Cancels an in-flight load ([`PanePhase::Loading`] or [`PanePhase::Streaming`]).
    ///
    /// Restores the exact validity and phase of the previous content:
    /// - Prior [`PanePhase::Ready`] → restores `Ready` and restarts background watch registration.
    /// - Prior [`PanePhase::Disconnected`] → restores `Disconnected` with its original `since`
    ///   timestamp (never promotes to `Ready` or starts a watch).
    /// - Prior incomplete [`PanePhase::Streaming`] → reloads that location from scratch
    ///   (never promotes partial rows to `Ready`).
    /// - No prior content → clears listing and enters [`PanePhase::Idle`].
    pub fn cancel(&mut self, now: Instant) -> ListingUpdate {
        if !self.phase.is_loading() {
            return ListingUpdate {
                changed: false,
                remaps: Vec::new(),
                provisional_remap: None,
                next_deadline: self.next_deadline(),
            };
        }

        self.cancel_active_read();
        self.clear_watch();
        self.bump_generation();
        self.target_view = self.committed_view.clone();
        let previous = self.previous.take();
        match previous {
            Some(PreviousContent::Ready {
                location,
                reconnect_used,
            }) => {
                // Registration can fail synchronously and disconnect immediately.
                self.reconnect_used = reconnect_used;
                self.phase = PanePhase::Ready {
                    location: location.clone(),
                };
                self.begin_watch_registration(&location, now, 1);
            }
            Some(PreviousContent::Disconnected {
                location,
                since,
                reconnect_at,
                reconnect_used,
            }) => {
                self.phase = PanePhase::Disconnected { location, since };
                self.reconnect_at = reconnect_at;
                self.reconnect_used = reconnect_used;
            }
            Some(PreviousContent::Incomplete { location, view, .. }) => {
                self.target_view = view;
                return self.start_generation(location, now, None, self.show_hidden());
            }
            None => {
                self.listing = None;
                self.phase = PanePhase::Idle;
            }
        }
        ListingUpdate {
            changed: true,
            remaps: Vec::new(),
            provisional_remap: None,
            next_deadline: self.next_deadline(),
        }
    }

    /// Advances load-stage and watch timers to `now` without polling active read/watch streams.
    pub fn tick(&mut self, now: Instant) -> ListingUpdate {
        self.reap_abandoned_watches();
        let changed = self.advance_timers(now);
        ListingUpdate {
            changed,
            remaps: Vec::new(),
            provisional_remap: None,
            next_deadline: self.next_deadline(),
        }
    }

    /// Drains reader events, pending watch registrations, live watcher signals, and
    /// advances load-stage and watch timers to `now`.
    pub fn poll(&mut self, now: Instant) -> ListingUpdate {
        self.reap_abandoned_watches();
        let mut changed = false;
        let mut remaps = Vec::new();
        let mut provisional_remap = None;

        let was_waiting_for_slot = matches!(self.watch_status, WatchStatus::WaitingForSlot { .. });

        // Only the current job can publish; old wakes merely poll this handle.
        changed |= self.poll_view(now, &mut remaps);
        // 1. Drain events from the active read.
        if self.active_read.is_some() {
            let (read_changed, mut read_remaps, prov) = self.poll_read(now);
            changed |= read_changed;
            remaps.append(&mut read_remaps);
            if prov.is_some() {
                provisional_remap = prov;
            }
        }

        // 2. Poll any in-flight background watcher registration, or try acquiring a deferred
        //    per-server watch slot (e.g. right after another pane wakes us on slot release).
        if self.pending_watch.is_some() && self.poll_pending_watch(now) {
            changed = true;
        } else if was_waiting_for_slot
            && let PanePhase::Ready { location } = &self.phase
            && let WatchStatus::WaitingForSlot {
                next_attempt,
                next_check_at,
            } = self.watch_status
        {
            let location = location.clone();
            if self.try_acquire_deferred_watch_slot(&location, now, next_attempt, next_check_at) {
                changed = true;
            }
        }

        // 3. Drain events from the active watcher (only when Ready).
        if self.active_watch.is_some() && matches!(self.phase, PanePhase::Ready { .. }) {
            let watch_gen = self
                .active_watch
                .as_ref()
                .map(|w| w.generation)
                .unwrap_or(Generation(0));
            if watch_gen != self.generation {
                self.active_watch = None;
                self.watch_status = WatchStatus::Inactive;
                self.dropped_stale_events += 1;
            } else if let Some(watch) = self.active_watch.as_mut() {
                let signals = watch.handle.take();
                if !signals.is_empty() {
                    changed |= self.handle_watch_report(watch_gen, signals, now).changed;
                }
            }
        }

        // 4. Advance load-stage and watch timers (including bounded watch retries).
        if self.advance_timers(now) {
            changed = true;
        }

        ListingUpdate {
            changed,
            remaps,
            provisional_remap,
            next_deadline: self.next_deadline(),
        }
    }

    /// Applies a watcher report tagged with `generation`.
    ///
    /// Reports from an older generation or arriving before [`PanePhase::Ready`] are
    /// dropped and counted in [`Self::dropped_stale_events`].
    pub fn handle_watch_report(
        &mut self,
        generation: Generation,
        signals: Vec<Signal>,
        now: Instant,
    ) -> ListingUpdate {
        if generation != self.generation {
            self.dropped_stale_events += signals.len();
            return ListingUpdate {
                changed: false,
                remaps: Vec::new(),
                provisional_remap: None,
                next_deadline: self.next_deadline(),
            };
        }
        let location = match &self.phase {
            PanePhase::Ready { location } => location.clone(),
            _ => {
                self.dropped_stale_events += signals.len();
                return ListingUpdate {
                    changed: false,
                    remaps: Vec::new(),
                    provisional_remap: None,
                    next_deadline: self.next_deadline(),
                };
            }
        };

        self.touched.note(&signals);
        let changed = !signals.is_empty();
        if signals.contains(&Signal::Lost) {
            self.cancel_active_read();
            if self.reachability.is_remote(&location) {
                self.disconnect_remote(location, now);
            } else {
                return self.refresh(now);
            }
        } else if changed {
            self.invalidate(now);
        }
        ListingUpdate {
            changed,
            remaps: Vec::new(),
            provisional_remap: None,
            next_deadline: self.next_deadline(),
        }
    }

    fn capture_previous_content(&mut self, now: Instant) -> Option<PreviousContent> {
        match &self.phase {
            PanePhase::Ready { location } => Some(PreviousContent::Ready {
                location: location.clone(),
                reconnect_used: self.recovery_spent(now),
            }),
            PanePhase::Disconnected { location, since } => Some(PreviousContent::Disconnected {
                location: location.clone(),
                since: *since,
                reconnect_at: self.reconnect_at,
                reconnect_used: self.reconnect_used,
            }),
            PanePhase::Streaming { target, .. } => {
                let location = target.clone();
                self.active_read.take().map(|mut read| {
                    read.handle.cancel();
                    PreviousContent::Incomplete {
                        location,
                        stream: read.stream,
                        view: read.view,
                    }
                })
            }
            // Navigating again while still Loading preserves whatever valid previous content
            // was already saved before this in-flight load started.
            PanePhase::Loading { .. } => self.previous.take(),
            PanePhase::Idle | PanePhase::Failed(_) => None,
        }
    }

    fn bump_generation(&mut self) -> Generation {
        self.had_item_error = false;
        self.invalidated_or_replaced = false;
        self.touched = Touched::default();
        self.generation = Generation(self.generation.0 + 1);
        self.generation
    }

    fn cancel_active_read(&mut self) {
        if let Some(mut read) = self.active_read.take() {
            read.handle.cancel();
        }
    }

    fn abandon_pending_watch(&mut self, mut pending: PendingWatchSlot<W::Pending>) {
        pending.handle.cancel();
        if pending.handle.is_in_flight() {
            self.abandoned_watches.push(AbandonedWatch {
                server_key: pending.server_key,
                handle: pending.handle,
            });
        }
    }

    fn reap_abandoned_watches(&mut self) {
        self.abandoned_watches.retain_mut(|abandoned| {
            if abandoned.handle.is_in_flight() {
                true
            } else {
                // Ensure any late result is dropped cleanly before releasing the handle.
                abandoned.handle.cancel();
                false
            }
        });
    }

    fn clear_watch(&mut self) {
        self.reconcile_at = None;
        self.refresh_retry = None;
        self.reconnect_at = None;
        self.reconnect_used = false;
        self.refresh_failures = 0;
        self.refresh_error = None;
        self.read_due = None;
        self.dirty = false;
        if let Some(pending) = self.pending_watch.take() {
            self.abandon_pending_watch(pending);
        }
        self.active_watch = None;
        self.watch_status = WatchStatus::Inactive;
    }

    fn start_generation(
        &mut self,
        location: Location,
        now: Instant,
        previous: Option<PreviousContent>,
        show_hidden: bool,
    ) -> ListingUpdate {
        self.reap_abandoned_watches();
        let generation = self.bump_generation();
        self.cancel_active_read();
        self.clear_watch();
        self.previous = previous;
        self.cancel_view();
        self.target_view.show_hidden = show_hidden;

        if let Some(reason) = self.reachability.check(&location, now) {
            self.previous = None;
            self.listing = None;
            self.phase = PanePhase::Failed(ListingError::unreachable(location, reason));
            if self.managed {
                // Nobody tried it. Its owner does, once the server may answer.
                self.read_due = Some(now + views::QUARANTINE_CHECK);
            }
            return ListingUpdate {
                changed: true,
                remaps: Vec::new(),
                provisional_remap: None,
                next_deadline: None,
            };
        }

        let Some(folder_path) = location.as_folder() else {
            self.previous = None;
            self.listing = None;
            self.phase = PanePhase::Failed(ListingError::unexpected_stop(location));
            return ListingUpdate {
                changed: true,
                remaps: Vec::new(),
                provisional_remap: None,
                next_deadline: None,
            };
        };

        let server_key = self.reachability.remote_key(&location);
        let is_remote = server_key.is_some();
        let admission_token = self.reachability.admission_token(&location);
        let admitted_wall = SystemTime::now();
        match self
            .reader
            .start_read(folder_path, self.batch_options, self.target_view.clone())
        {
            Ok(handle) => {
                let id = handle.id();
                self.active_read = Some(ActiveRead {
                    id,
                    generation,
                    target: location.clone(),
                    admitted_at: now,
                    admitted_wall,
                    admission_token,
                    server_key,
                    handle,
                    stream: StreamBuffer::default(),
                    view: self.target_view.clone(),
                    background: false,
                    batches_received: 0,
                });
                self.phase = PanePhase::Loading {
                    target: location,
                    stage: LoadStage::Quiet,
                    started_at: now,
                };
                ListingUpdate {
                    changed: true,
                    remaps: Vec::new(),
                    provisional_remap: None,
                    next_deadline: self.next_deadline(),
                }
            }
            Err(err) => {
                if is_timeout_or_unreachable_io(&err) {
                    self.reachability
                        .timeout_for(&location, server_key.as_deref(), now);
                }
                self.previous = None;
                self.listing = None;
                self.phase = PanePhase::Failed(ListingError::from_io(location, &err, is_remote));
                ListingUpdate {
                    changed: true,
                    remaps: Vec::new(),
                    provisional_remap: None,
                    next_deadline: None,
                }
            }
        }
    }

    fn begin_watch_registration(&mut self, location: &Location, now: Instant, attempt: u32) {
        self.reap_abandoned_watches();
        if let Some(pending) = self.pending_watch.take() {
            self.abandon_pending_watch(pending);
        }
        // During local renewal keep draining the old registration until its
        // replacement is live. Navigation already called clear_watch().

        let Some(folder_path) = location.as_folder() else {
            self.watch_status = WatchStatus::Inactive;
            return;
        };

        let is_remote = self.reachability.is_remote(location);
        let server_key = self.reachability.remote_key(location);

        // Respect Reachability::check before starting or retrying a watch registration.
        if let Some(reason) = self.reachability.check(location, now) {
            if is_remote {
                self.disconnect_remote(location.clone(), now);
            } else {
                self.watch_status = WatchStatus::Failed {
                    reason,
                    attempts: MAX_WATCH_START_ATTEMPTS,
                    next_retry_at: None,
                };
            }
            return;
        }

        // Enforce per-server bound on in-flight (including abandoned) watch registrations
        // without consuming the retry budget: defer in WaitingForSlot until the slot frees.
        if let Some(key) = &server_key
            && self.in_flight_watches_for_server(key) >= MAX_PENDING_WATCHES_PER_SERVER
        {
            self.defer_watch_for_busy_slot(attempt, now);
            return;
        }

        let options = WatchOptions {
            remote_key: server_key.clone(),
        };
        match self.watcher.start_watch(folder_path, options) {
            Ok(WatchInit::Started(handle)) => {
                self.pending_watch = Some(PendingWatchSlot {
                    generation: self.generation,
                    location: location.clone(),
                    server_key,
                    attempt,
                    started_at: now,
                    handle,
                });
                self.watch_status = WatchStatus::Pending {
                    attempt,
                    started_at: now,
                };
            }
            Ok(WatchInit::ServerBusy) => {
                self.defer_watch_for_busy_slot(attempt, now);
            }
            Err(err) => {
                self.handle_watch_registration_error(
                    location,
                    server_key.as_deref(),
                    &err,
                    attempt,
                    now,
                );
            }
        }
    }

    fn defer_watch_for_busy_slot(&mut self, next_attempt: u32, now: Instant) {
        let next_check_at = now.checked_add(WATCH_SLOT_POLL_DELAY).unwrap_or(now);
        self.watch_status = WatchStatus::WaitingForSlot {
            next_attempt,
            next_check_at,
        };
    }

    /// Re-attempts acquiring a deferred per-server watch slot without consuming an attempt.
    /// Returns `true` if phase or watch status meaningfully changed (left `WaitingForSlot`).
    fn try_acquire_deferred_watch_slot(
        &mut self,
        location: &Location,
        now: Instant,
        next_attempt: u32,
        prev_check_at: Instant,
    ) -> bool {
        self.begin_watch_registration(location, now, next_attempt);
        match &mut self.watch_status {
            WatchStatus::WaitingForSlot { next_check_at, .. } => {
                if now < prev_check_at {
                    // Keep the existing scheduled deadline on early polls so calling poll()
                    // does not endlessly push out next_check_at or report spurious changes.
                    *next_check_at = prev_check_at;
                }
                false
            }
            _ => true,
        }
    }

    fn poll_pending_watch(&mut self, now: Instant) -> bool {
        let Some(pending) = self.pending_watch.as_mut() else {
            return false;
        };
        match pending.handle.poll_ready() {
            WatchStart::Pending => false,
            WatchStart::Ready(handle) => {
                let Some(pending) = self.pending_watch.take() else {
                    return false;
                };
                if pending.generation != self.generation
                    || !matches!(self.phase, PanePhase::Ready { .. })
                {
                    drop(handle);
                    self.dropped_stale_events += 1;
                    return false;
                }
                let replacing = self.active_watch.is_some();
                self.active_watch = Some(ActiveWatch {
                    generation: pending.generation,
                    local: pending.server_key.is_none(),
                    handle,
                    caught_up_at: None,
                });
                self.watch_status = WatchStatus::Active;
                if self.reachability.is_remote(&pending.location) {
                    // No periodic reads on shares. Cover the gap between the
                    // initial enumeration and successful native registration.
                    self.recover_remote(now);
                } else {
                    self.schedule_reconcile(now);
                    if replacing {
                        // The retiring backend may have queued or silently
                        // missed mutations after the periodic scan started.
                        self.invalidate(now);
                    }
                }
                true
            }
            WatchStart::Failed(err) => {
                let Some(pending) = self.pending_watch.take() else {
                    return false;
                };
                if pending.generation != self.generation
                    || !matches!(self.phase, PanePhase::Ready { .. })
                {
                    self.dropped_stale_events += 1;
                    return false;
                }
                self.handle_watch_registration_error(
                    &pending.location,
                    pending.server_key.as_deref(),
                    &err,
                    pending.attempt,
                    now,
                );
                true
            }
        }
    }

    fn handle_watch_registration_error(
        &mut self,
        location: &Location,
        server_key: Option<&str>,
        err: &io::Error,
        attempt: u32,
        now: Instant,
    ) {
        if server_key.is_some() && is_timeout_or_unreachable_io(err) {
            self.reachability.timeout_for(location, server_key, now);
            self.disconnect_remote(location.clone(), now);
            return;
        }
        self.record_watch_failure(err.to_string(), attempt, now);
    }

    /// Evaluate before retiring a watch, so time spent away never counts
    /// toward its stability window when navigation is cancelled.
    fn recovery_spent(&self, now: Instant) -> bool {
        // A successful scan can race a queued Lost on the very same poll.
        // Only a watch that stayed up for a full quarantine interval earns
        // a fresh recovery attempt.
        let stable = self
            .active_watch
            .as_ref()
            .and_then(|watch| watch.caught_up_at)
            .is_some_and(|at| now.saturating_duration_since(at) >= crate::net::UNREACHABLE_TTL);
        self.reconnect_used && !stable
    }

    fn disconnect_remote(&mut self, location: Location, now: Instant) {
        let reconnect_used = self.recovery_spent(now);
        self.cancel_active_read();
        self.clear_watch();
        self.reconnect_used = reconnect_used;
        if !matches!(self.phase, PanePhase::Disconnected { .. }) {
            self.phase = PanePhase::Disconnected {
                location,
                since: now,
            };
            // A single recovery opportunity after the quarantine, never a
            // periodic probe. A failed reconnect retains the original date.
            if !reconnect_used {
                self.reconnect_at = Some(now + crate::net::UNREACHABLE_TTL);
            }
        }
        // A deferred view belongs to the retained snapshot even if another
        // pane quarantined the server before a dirty follow-up could start.
        if !self.view_pending() && self.committed_view != self.target_view {
            self.request_view(now);
        }
    }

    fn record_watch_failure(&mut self, reason: String, attempts: u32, now: Instant) {
        let next_retry_at = if attempts < MAX_WATCH_START_ATTEMPTS {
            now.checked_add(WATCH_RETRY_DELAY)
        } else {
            None
        };
        self.watch_status = WatchStatus::Failed {
            reason,
            attempts,
            next_retry_at,
        };
        if self.managed && next_retry_at.is_none() && self.reconcile_at.is_none() {
            // Nothing will report changes, so look for them.
            self.schedule_reconcile(now);
        }
    }

    fn read_timed_out(&mut self, target: Location, now: Instant) {
        let key = self
            .active_read
            .as_ref()
            .and_then(|r| r.server_key.as_deref());
        self.reachability.timeout_for(&target, key, now);
        self.cancel_active_read();
        self.previous = None;
        self.listing = None;
        self.phase = PanePhase::Failed(ListingError::timed_out(target));
    }

    fn advance_timers(&mut self, now: Instant) -> bool {
        let mut changed = false;
        changed |= self.advance_jobs(now);

        // 1. Load-stage timers (150 ms / 2 s / 15 s).
        match &mut self.phase {
            PanePhase::Loading {
                target,
                stage,
                started_at,
            } => {
                let elapsed = now.saturating_duration_since(*started_at);
                if elapsed >= TIMEOUT_AFTER {
                    let target = target.clone();
                    self.read_timed_out(target, now);
                    changed = true;
                } else {
                    let next_stage = if elapsed >= CONNECTING_AFTER {
                        LoadStage::Connecting
                    } else if elapsed >= PROGRESS_LINE_AFTER {
                        LoadStage::ProgressLine
                    } else {
                        LoadStage::Quiet
                    };
                    if next_stage != *stage {
                        *stage = next_stage;
                        changed = true;
                    }
                }
            }
            PanePhase::Streaming {
                target, started_at, ..
            } => {
                let elapsed = now.saturating_duration_since(*started_at);
                if elapsed >= TIMEOUT_AFTER {
                    let target = target.clone();
                    self.read_timed_out(target, now);
                    changed = true;
                }
            }
            PanePhase::Idle
            | PanePhase::Ready { .. }
            | PanePhase::Disconnected { .. }
            | PanePhase::Failed(_) => {}
        }

        // 2. Background watcher registration timeout.
        if let Some(pending) = self.pending_watch.as_ref()
            && now.saturating_duration_since(pending.started_at) >= WATCH_START_TIMEOUT
            && let Some(timed_out) = self.pending_watch.take()
        {
            let generation = timed_out.generation;
            let location = timed_out.location.clone();
            let attempt = timed_out.attempt;
            let server_key = timed_out.server_key.clone();
            self.abandon_pending_watch(timed_out);
            if generation == self.generation && matches!(self.phase, PanePhase::Ready { .. }) {
                if server_key.is_some() {
                    self.reachability
                        .timeout_for(&location, server_key.as_deref(), now);
                    self.disconnect_remote(location, now);
                } else {
                    self.record_watch_failure(
                        "Watcher registration timed out.".to_string(),
                        attempt,
                        now,
                    );
                }
                changed = true;
            }
        }

        // 3. Deferred slot re-checks and bounded retries for failed watch registrations.
        if let PanePhase::Ready { location } = &self.phase {
            match self.watch_status {
                WatchStatus::WaitingForSlot {
                    next_attempt,
                    next_check_at,
                } if now >= next_check_at => {
                    let location = location.clone();
                    if self.try_acquire_deferred_watch_slot(
                        &location,
                        now,
                        next_attempt,
                        next_check_at,
                    ) {
                        changed = true;
                    }
                }
                WatchStatus::Failed {
                    attempts,
                    next_retry_at: Some(retry_at),
                    ..
                } if now >= retry_at => {
                    let location = location.clone();
                    let next_attempt = attempts + 1;
                    self.begin_watch_registration(&location, now, next_attempt);
                    changed = true;
                }
                _ => {}
            }
        }

        changed
    }
}
