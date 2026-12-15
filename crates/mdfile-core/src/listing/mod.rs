//! A pane's folder listing over `dirlist` + `dirwatch` with deterministic load stages.
//!
//! [`PaneListing`] is a headless state machine driven by an explicit `now: Instant`
//! argument — it never reads the system clock and never performs disk I/O directly.
//! All filesystem reads and watches sit behind [`FolderReader`] and [`FolderWatcher`],
//! with [`real::RealFolderReader`] and [`real::RealFolderWatcher`] providing the thin
//! production adapters over `mdshared_app::dirlist::FolderRead` and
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
//!   [`PanePhase::Streaming`] immediately and append batches in arrival order in
//!   `O(batch.len())` time without sorting or shifting existing rows. If a filter or
//!   hidden-items change removes the last visible provisional row while enumeration is
//!   still in flight, the pane returns to [`PanePhase::Loading`] at the stage matching
//!   the elapsed time (`Quiet` / `ProgressLine` / `Connecting` / `Failed(TimedOut)`).
//! - `Complete`: install the complete sorted listing once ([`PanePhase::Ready`]),
//!   returning both a committed-to-final [`Remap`] (preserving path-based selection on
//!   same-folder refreshes/rescans) and a provisional-to-final [`ProvisionalRemap`]
//!   when completing from [`PanePhase::Streaming`], then start watcher registration off
//!   the UI thread ([`WatchStatus::Pending`]).
//! - **Current caller-thread work on `Complete`:** sorting, lower-cased key building,
//!   path indexing, and installing the full listing inside `Listing::set_entries` still
//!   run on the caller thread until M1 task 5 (toolkit F1b part 2) moves listing
//!   preparation and disposal off the UI thread.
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
use mdshared_app::dirlist::{BatchOptions, Column, Entry, Listing, ReadId, Remap, Sort};
use mdshared_app::dirwatch::Signal;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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

/// Maximum entry count for cloning an initial baseline into a local watcher.
///
/// Above this threshold we skip cloning `Listing::all()` on the UI thread to protect
/// the 100,000-entry listing budget (PLAN §1, S8); the watcher establishes its baseline
/// on its first recovery cycle instead.
const WATCH_BASELINE_CAP: usize = 4_096;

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
/// construct read IDs without spawning a real `FolderRead`.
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

impl From<ReadId> for ReaderId {
    fn from(id: ReadId) -> Self {
        Self(id.get())
    }
}

/// Incremental update delivered by a [`ReadHandle`].
///
/// Mirrors [`mdshared_app::dirlist::ReadEvent`] while staying constructible in
/// headless tests without touching the filesystem.
#[derive(Debug)]
pub enum ReaderEvent {
    /// A non-empty batch of entries usable for display before the full listing is ready.
    Batch { id: ReaderId, entries: Vec<Entry> },
    /// An I/O error encountered while opening the folder or reading a single entry.
    ///
    /// Single unreadable entries are skipped and reading continues; a folder-open error
    /// is followed by [`Complete`](Self::Complete) and returned by [`ReadHandle::take_checked`].
    Error { id: ReaderId, error: io::Error },
    /// The read finished and no further batches will arrive for this read.
    Complete { id: ReaderId, total: usize },
}

impl ReaderEvent {
    /// The [`ReaderId`] of the read that produced this event.
    pub fn id(&self) -> ReaderId {
        match self {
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

    /// Takes the complete listing (or folder-open error) once [`ReaderEvent::Complete`]
    /// has been observed.
    fn take_checked(&mut self) -> Option<io::Result<Vec<Entry>>>;

    /// Cancels and abandons the read without blocking.
    fn cancel(&mut self);
}

/// Factory for starting background folder reads.
pub trait FolderReader {
    type Read: ReadHandle;

    /// Starts streaming entries from `path` using `options`.
    fn start_read(&mut self, path: &FolderPath, options: BatchOptions) -> io::Result<Self::Read>;
}

/// Options passed when starting a folder watch.
#[derive(Clone, Debug)]
pub struct WatchOptions {
    /// Whether periodic full-directory reconciliation is enabled.
    ///
    /// Disabled on remote/network folders (UNC and mapped network drives) per PLAN §3.10.
    pub periodic_reconcile: bool,
    /// Optional initial listing baseline for local reconciliation.
    pub initial_entries: Option<Vec<Entry>>,
    /// Remote server key used to bound concurrent/stuck registrations per server, or `None`
    /// for local folders.
    pub remote_key: Option<String>,
}

/// Handle to an active, already-registered folder watcher.
pub trait WatchHandle {
    /// Drains settled watcher signals and any attached full-directory snapshot.
    fn take_with_snapshot(&mut self) -> (Vec<Signal>, Option<Vec<Entry>>);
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

/// Path-based row mapping from provisional streamed rows to final sorted [`Listing`] rows
/// when [`PanePhase::Streaming`] finishes into [`PanePhase::Ready`].
///
/// Mirrors [`mdshared_app::dirlist::Remap`]'s lookup interface so task 6 can carry
/// selection and scroll anchors from provisional rows onto the final sorted list via
/// `selection.remap(remap.mapping())`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvisionalRemap {
    new_of: Vec<Option<usize>>,
}

impl ProvisionalRemap {
    fn between(stream: &StreamBuffer, final_listing: &Listing) -> Self {
        let mut at: HashMap<&Path, usize> = HashMap::with_capacity(final_listing.len());
        for (row, entry) in final_listing.visible().enumerate() {
            at.insert(entry.path.as_path(), row);
        }
        let new_of = stream
            .visible
            .iter()
            .map(|&idx| at.get(stream.entries[idx].path.as_path()).copied())
            .collect();
        Self { new_of }
    }

    /// Returns the new row index in the final sorted [`Listing`] for provisional row `old`,
    /// or `None` if that entry is absent or hidden/filtered in the final listing.
    pub fn get(&self, old: usize) -> Option<usize> {
        self.new_of.get(old).copied().flatten()
    }

    /// Number of provisional visible rows this remap covers.
    pub fn len(&self) -> usize {
        self.new_of.len()
    }

    /// Returns `true` if there were no provisional visible rows.
    pub fn is_empty(&self) -> bool {
        self.new_of.is_empty()
    }

    /// Returns a mapping closure matching [`mdshared_app::dirlist::Remap::mapping`],
    /// for `selection.remap(remap.mapping())`.
    pub fn mapping(&self) -> impl Fn(usize) -> Option<usize> + '_ {
        |old| self.get(old)
    }
}

/// Result of a state-machine step (`navigate`, `refresh`, `retry`, `cancel`, `poll`, `tick`).
///
/// # Which remap applies when
///
/// - **`provisional_remap` is `Some` (provisional → final):** the pane transitioned from
///   [`PanePhase::Streaming`] to [`PanePhase::Ready`] on this step. If the caller's active
///   selection or scroll anchor indexes into the displayed provisional rows, apply
///   `provisional_remap` (path-based from provisional rows to final sorted rows).
/// - **`remaps` (committed → final):** records edits to the committed [`Listing`]:
///   - During [`PanePhase::Ready`] live watcher updates (`Signal::Changed`, `Signal::Rescan`
///     with snapshot), apply `remaps` in order to the displayed rows.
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
    /// Row remaps produced on the committed [`Listing`], in application order.
    pub remaps: Vec<Remap>,
    /// Path-based remap from provisional streamed rows → final sorted rows when
    /// completing out of [`PanePhase::Streaming`]; `None` otherwise.
    pub provisional_remap: Option<ProvisionalRemap>,
    /// Next instant when [`PaneListing::tick`] or [`PaneListing::poll`] should be called
    /// to advance load-stage or watch timers, or `None` when no timer is active.
    pub next_deadline: Option<Instant>,
}

/// Provisional arrival-order buffer used while streaming batches before `Complete`.
///
/// Appending a batch is strictly `O(batch.len())` (no sorting or vector shifts).
struct StreamBuffer {
    folder: PathBuf,
    // A navigation may reveal a hidden target without changing the prior view.
    show_hidden: bool,
    entries: Vec<Entry>,
    visible: Vec<usize>,
}

impl StreamBuffer {
    fn new(folder: PathBuf, show_hidden: bool) -> Self {
        Self {
            folder,
            show_hidden,
            entries: Vec::new(),
            visible: Vec::new(),
        }
    }

    /// Appends `batch` in `O(batch.len())` time and returns `(accepted, newly_visible)`.
    fn push_batch(&mut self, batch: Vec<Entry>, filter_needle: &str) -> (usize, usize) {
        let mut accepted = 0;
        let mut newly_visible = 0;
        self.entries.reserve(batch.len());
        for entry in batch {
            if entry.path.parent() != Some(self.folder.as_path()) {
                continue;
            }
            let visible = entry_matches_view(&entry, self.show_hidden, filter_needle);
            let idx = self.entries.len();
            self.entries.push(entry);
            accepted += 1;
            if visible {
                self.visible.push(idx);
                newly_visible += 1;
            }
        }
        (accepted, newly_visible)
    }

    fn rebuild_visible(&mut self, filter_needle: &str) {
        self.visible.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            if entry_matches_view(entry, self.show_hidden, filter_needle) {
                self.visible.push(idx);
            }
        }
    }

    fn visible_len(&self) -> usize {
        self.visible.len()
    }

    fn total_len(&self) -> usize {
        self.entries.len()
    }

    fn row(&self, index: usize) -> Option<&Entry> {
        self.visible.get(index).map(|&idx| &self.entries[idx])
    }
}

fn entry_matches_view(entry: &Entry, show_hidden: bool, filter_needle: &str) -> bool {
    if !show_hidden && entry.hidden {
        return false;
    }
    if filter_needle.is_empty() {
        return true;
    }
    entry.name.to_lowercase().contains(filter_needle)
}

/// Zero-allocation iterator over the rows currently displayed by a [`PaneListing`].
pub struct VisibleEntries<'a> {
    inner: VisibleEntriesInner<'a>,
}

enum VisibleEntriesInner<'a> {
    Empty,
    Listing {
        listing: &'a Listing,
        index: usize,
        len: usize,
    },
    Stream {
        entries: &'a [Entry],
        visible: std::slice::Iter<'a, usize>,
    },
}

impl<'a> Iterator for VisibleEntries<'a> {
    type Item = &'a Entry;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            VisibleEntriesInner::Empty => None,
            VisibleEntriesInner::Listing {
                listing,
                index,
                len,
            } => {
                if *index >= *len {
                    return None;
                }
                let row = listing.entry(*index);
                *index += 1;
                row
            }
            VisibleEntriesInner::Stream { entries, visible } => {
                visible.next().map(|&idx| &entries[idx])
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl ExactSizeIterator for VisibleEntries<'_> {
    fn len(&self) -> usize {
        match &self.inner {
            VisibleEntriesInner::Empty => 0,
            VisibleEntriesInner::Listing { index, len, .. } => len.saturating_sub(*index),
            VisibleEntriesInner::Stream { visible, .. } => visible.len(),
        }
    }
}

/// Preserved state of the content displayed prior to an in-flight navigation/refresh,
/// keeping its exact validity and phase so [`PaneListing::cancel`] never promotes
/// incomplete or disconnected content to [`PanePhase::Ready`].
enum PreviousContent {
    /// Complete listing held in `self.listing`.
    Ready { location: Location },
    /// Last complete listing of a dropped remote share held in `self.listing`.
    Disconnected { location: Location, since: Instant },
    /// Partial streamed rows from an unfinished load (never valid as `Ready`).
    Incomplete {
        location: Location,
        stream: StreamBuffer,
    },
}

impl PreviousContent {
    fn location(&self) -> &Location {
        match self {
            Self::Ready { location }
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
    admission_token: u64,
    handle: H,
    stream: StreamBuffer,
    batches_received: usize,
    entry_errors: usize,
    /// Set once provisional rows for `target` have been displayed; prevents flashing
    /// a prior folder back if a filter/hidden toggle later hides all provisional rows.
    ever_shown_stream: bool,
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
    handle: W,
}

/// A pane's listing model combining `dirlist::Listing`, linear-time batch streaming,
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
    /// The target survives a failed read (including rejection before a stream exists).
    /// Its visibility can differ from the committed listing until completion or cancellation.
    target_show_hidden: bool,
    /// Committed complete listing (displayed in `Ready`, `Disconnected`, and during
    /// `Loading(Quiet)` when `previous` is `Ready` or `Disconnected` and no provisional
    /// rows for the new target have been shown). Kept untouched during streaming so
    /// same-folder refreshes produce path-based [`Remap`]s on `Complete`.
    listing: Listing,
    /// Lower-cased copy of `listing.filter()` for fast `StreamBuffer` visibility checks.
    filter_needle: String,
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
            target_show_hidden: false,
            listing: Listing::new(),
            filter_needle: String::new(),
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
        matches!(self.watch_status, WatchStatus::Active) && self.active_watch.is_some()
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
        let ever_shown = self
            .active_read
            .as_ref()
            .is_some_and(|read| read.ever_shown_stream);
        !ever_shown
            && matches!(
                self.phase,
                PanePhase::Loading {
                    stage: LoadStage::Quiet,
                    ..
                }
            )
            && self.previous.is_some()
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

    /// Returns the committed sorted [`Listing`] when it is the active displayed content
    /// (`Ready`, `Disconnected`, or `Loading(Quiet)` preserving a complete prior listing).
    ///
    /// Returns `None` during `Idle`, `ProgressLine`, `Connecting`, `Streaming`, and `Failed`
    /// so callers cannot accidentally render stale rows. Use [`Self::row_count`],
    /// [`Self::row`], and [`Self::visible_entries`] to read displayed rows uniformly across
    /// all phases (including provisional streamed rows).
    pub fn listing(&self) -> Option<&Listing> {
        match &self.phase {
            PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => Some(&self.listing),
            PanePhase::Loading { .. } if self.is_showing_previous() => match self.previous {
                Some(PreviousContent::Ready { .. } | PreviousContent::Disconnected { .. }) => {
                    Some(&self.listing)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Number of visible rows currently displayed.
    pub fn row_count(&self) -> usize {
        match &self.phase {
            PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => self.listing.len(),
            PanePhase::Streaming { .. } => self
                .active_read
                .as_ref()
                .map_or(0, |r| r.stream.visible_len()),
            PanePhase::Loading { .. } if self.is_showing_previous() => match &self.previous {
                Some(PreviousContent::Ready { .. } | PreviousContent::Disconnected { .. }) => {
                    self.listing.len()
                }
                Some(PreviousContent::Incomplete { stream, .. }) => stream.visible_len(),
                None => 0,
            },
            PanePhase::Idle | PanePhase::Loading { .. } | PanePhase::Failed(_) => 0,
        }
    }

    /// Returns `true` when zero visible rows are currently displayed.
    pub fn is_empty(&self) -> bool {
        self.row_count() == 0
    }

    /// Total number of entries (including hidden/filtered) backing the currently displayed content.
    pub fn total_entries(&self) -> usize {
        match &self.phase {
            PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => self.listing.all().len(),
            PanePhase::Streaming { .. } => self
                .active_read
                .as_ref()
                .map_or(0, |r| r.stream.total_len()),
            PanePhase::Loading { .. } if self.is_showing_previous() => match &self.previous {
                Some(PreviousContent::Ready { .. } | PreviousContent::Disconnected { .. }) => {
                    self.listing.all().len()
                }
                Some(PreviousContent::Incomplete { stream, .. }) => stream.total_len(),
                None => 0,
            },
            PanePhase::Idle | PanePhase::Loading { .. } | PanePhase::Failed(_) => 0,
        }
    }

    /// Returns the displayed entry at `index`, or `None` if out of bounds.
    pub fn row(&self, index: usize) -> Option<&Entry> {
        match &self.phase {
            PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => self.listing.entry(index),
            PanePhase::Streaming { .. } => {
                self.active_read.as_ref().and_then(|r| r.stream.row(index))
            }
            PanePhase::Loading { .. } if self.is_showing_previous() => match &self.previous {
                Some(PreviousContent::Ready { .. } | PreviousContent::Disconnected { .. }) => {
                    self.listing.entry(index)
                }
                Some(PreviousContent::Incomplete { stream, .. }) => stream.row(index),
                None => None,
            },
            PanePhase::Idle | PanePhase::Loading { .. } | PanePhase::Failed(_) => None,
        }
    }

    /// Iterates over the visible rows currently displayed by the pane.
    pub fn visible_entries(&self) -> VisibleEntries<'_> {
        let inner = match &self.phase {
            PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => {
                VisibleEntriesInner::Listing {
                    listing: &self.listing,
                    index: 0,
                    len: self.listing.len(),
                }
            }
            PanePhase::Streaming { .. } => match &self.active_read {
                Some(read) => VisibleEntriesInner::Stream {
                    entries: &read.stream.entries,
                    visible: read.stream.visible.iter(),
                },
                None => VisibleEntriesInner::Empty,
            },
            PanePhase::Loading { .. } if self.is_showing_previous() => match &self.previous {
                Some(PreviousContent::Ready { .. } | PreviousContent::Disconnected { .. }) => {
                    VisibleEntriesInner::Listing {
                        listing: &self.listing,
                        index: 0,
                        len: self.listing.len(),
                    }
                }
                Some(PreviousContent::Incomplete { stream, .. }) => VisibleEntriesInner::Stream {
                    entries: &stream.entries,
                    visible: stream.visible.iter(),
                },
                None => VisibleEntriesInner::Empty,
            },
            PanePhase::Idle | PanePhase::Loading { .. } | PanePhase::Failed(_) => {
                VisibleEntriesInner::Empty
            }
        };
        VisibleEntries { inner }
    }

    /// Returns the active sort order.
    pub fn sort(&self) -> Sort {
        self.listing.sort()
    }

    /// Returns the active name filter text.
    pub fn filter(&self) -> &str {
        self.listing.filter()
    }

    /// Visibility for the current target, including a failed target awaiting retry.
    pub fn show_hidden(&self) -> bool {
        self.target_show_hidden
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

    /// Changes the listing sort order and returns the committed listing's [`Remap`].
    pub fn set_sort(&mut self, sort: Sort) -> Remap {
        self.listing.set_sort(sort)
    }

    /// Toggles sorting on `column` and returns the committed listing's [`Remap`].
    pub fn toggle_sort(&mut self, column: Column) -> Remap {
        self.listing.toggle_sort(column)
    }

    /// Updates the local name filter at `now`, refreshing any in-flight stream buffer.
    ///
    /// - If buffered entries during [`PanePhase::Loading`] become visible, transitions
    ///   immediately to [`PanePhase::Streaming`].
    /// - If filtering removes the last visible provisional row during [`PanePhase::Streaming`],
    ///   transitions back to [`PanePhase::Loading`] at the stage matching `now - started_at`
    ///   (or [`PanePhase::Failed`] if `>= 15 s` have elapsed). Callers should re-check
    ///   [`Self::next_deadline`].
    pub fn set_filter(&mut self, filter: &str, now: Instant) -> Remap {
        self.filter_needle = filter.to_lowercase();
        let remap = self.listing.set_filter(filter);
        self.refresh_stream_visibility(now);
        remap
    }

    /// Shows or hides hidden entries at `now`, refreshing any in-flight stream buffer.
    ///
    /// Transitions between [`PanePhase::Loading`] and [`PanePhase::Streaming`] in both
    /// directions as visible provisional rows appear or disappear (using `now` to compute
    /// the elapsed loading stage). Callers should re-check [`Self::next_deadline`].
    pub fn set_show_hidden(&mut self, show: bool, now: Instant) -> Remap {
        self.target_show_hidden = show;
        let remap = self.listing.set_show_hidden(show);
        if let Some(read) = &mut self.active_read {
            read.stream.show_hidden = show;
        }
        if let Some(PreviousContent::Incomplete { stream, .. }) = &mut self.previous {
            stream.show_hidden = show;
        }
        self.refresh_stream_visibility(now);
        remap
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

        match (load_deadline, watch_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Navigates the pane to `location`, starting a new generation and streaming read.
    ///
    /// Keeps the previous content visible during the initial `0..150 ms` quiet window
    /// until the first usable (visible) batch arrives or `150 ms` elapses.
    pub fn navigate(&mut self, location: Location, now: Instant) -> ListingUpdate {
        self.navigate_with_hidden(location, self.show_hidden(), now)
    }

    /// Apply a visibility choice to the incoming generation only. During the quiet interval
    /// the previous rows keep their own visibility; cancelling restores that view unchanged.
    pub fn navigate_with_hidden(
        &mut self,
        location: Location,
        show_hidden: bool,
        now: Instant,
    ) -> ListingUpdate {
        let prev = self.capture_previous_content();
        self.start_generation(location, now, prev, show_hidden)
    }

    /// Refreshes the current target location with a new generation.
    ///
    /// On a same-folder refresh, the committed [`Listing`] stays untouched until
    /// `Complete`, so `set_entries` produces path-based [`Remap`]s preserving selection
    /// and scroll position.
    pub fn refresh(&mut self, now: Instant) -> ListingUpdate {
        let Some(target) = self.target_location().cloned() else {
            return ListingUpdate {
                changed: false,
                remaps: Vec::new(),
                provisional_remap: None,
                next_deadline: self.next_deadline(),
            };
        };
        self.navigate(target, now)
    }

    /// Retries loading the current location (from [`PanePhase::Failed`],
    /// [`PanePhase::Disconnected`], or any non-idle state).
    pub fn retry(&mut self, now: Instant) -> ListingUpdate {
        self.refresh(now)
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
        self.target_show_hidden = self.listing.show_hidden();

        let previous = self.previous.take();
        let mut remaps = Vec::new();
        match previous {
            Some(PreviousContent::Ready { location }) => {
                self.phase = PanePhase::Ready {
                    location: location.clone(),
                };
                self.begin_watch_registration(&location, now, 1);
            }
            Some(PreviousContent::Disconnected { location, since }) => {
                self.phase = PanePhase::Disconnected { location, since };
            }
            Some(PreviousContent::Incomplete { location, stream }) => {
                // Reload the incomplete location from scratch instead of promoting partial rows.
                return self.start_generation(location, now, None, stream.show_hidden);
            }
            None => {
                remaps.push(self.listing.set_folder(None));
                self.phase = PanePhase::Idle;
            }
        }

        ListingUpdate {
            changed: true,
            remaps,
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
                let (signals, snapshot) = watch.handle.take_with_snapshot();
                if !signals.is_empty() || snapshot.is_some() {
                    let update = self.handle_watch_report(watch_gen, signals, snapshot, now);
                    changed |= update.changed;
                    remaps.extend(update.remaps);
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
        mut snapshot: Option<Vec<Entry>>,
        now: Instant,
    ) -> ListingUpdate {
        if generation != self.generation {
            self.dropped_stale_events += signals.len().max(usize::from(snapshot.is_some()));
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
                self.dropped_stale_events += signals.len().max(usize::from(snapshot.is_some()));
                return ListingUpdate {
                    changed: false,
                    remaps: Vec::new(),
                    provisional_remap: None,
                    next_deadline: self.next_deadline(),
                };
            }
        };

        let mut changed = false;
        let mut remaps = Vec::new();
        let mut need_rescan = false;
        let mut lost = false;

        for signal in signals {
            match signal {
                Signal::Changed(change) => {
                    remaps.push(self.listing.apply(change));
                    changed = true;
                }
                Signal::Rescan => {
                    if let Some(entries) = snapshot.take() {
                        remaps.push(self.listing.set_entries(entries));
                        changed = true;
                    } else {
                        need_rescan = true;
                    }
                }
                Signal::Lost => {
                    lost = true;
                }
            }
        }

        if lost {
            self.clear_watch();
            if self.reachability.is_remote(&location) {
                self.phase = PanePhase::Disconnected {
                    location,
                    since: now,
                };
                changed = true;
            } else {
                let prev = Some(PreviousContent::Ready {
                    location: location.clone(),
                });
                let reload = self.start_generation(location, now, prev, self.listing.show_hidden());
                changed |= reload.changed;
                remaps.extend(reload.remaps);
            }
        } else if need_rescan {
            let prev = Some(PreviousContent::Ready {
                location: location.clone(),
            });
            let reload = self.start_generation(location, now, prev, self.listing.show_hidden());
            changed |= reload.changed;
            remaps.extend(reload.remaps);
        }

        ListingUpdate {
            changed,
            remaps,
            provisional_remap: None,
            next_deadline: self.next_deadline(),
        }
    }

    fn capture_previous_content(&mut self) -> Option<PreviousContent> {
        match &self.phase {
            PanePhase::Ready { location } => Some(PreviousContent::Ready {
                location: location.clone(),
            }),
            PanePhase::Disconnected { location, since } => Some(PreviousContent::Disconnected {
                location: location.clone(),
                since: *since,
            }),
            PanePhase::Streaming { target, .. } => {
                let location = target.clone();
                self.active_read.take().map(|mut read| {
                    read.handle.cancel();
                    PreviousContent::Incomplete {
                        location,
                        stream: read.stream,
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
        self.target_show_hidden = show_hidden;

        if let Some(reason) = self.reachability.check(&location, now) {
            self.previous = None;
            let mut remaps = Vec::new();
            if self.listing.folder().is_some() {
                remaps.push(self.listing.set_folder(None));
            }
            self.phase = PanePhase::Failed(ListingError::unreachable(location, reason));
            return ListingUpdate {
                changed: true,
                remaps,
                provisional_remap: None,
                next_deadline: None,
            };
        }

        let Some(folder_path) = location.as_folder() else {
            self.previous = None;
            let mut remaps = Vec::new();
            if self.listing.folder().is_some() {
                remaps.push(self.listing.set_folder(None));
            }
            self.phase = PanePhase::Failed(ListingError::unexpected_stop(location));
            return ListingUpdate {
                changed: true,
                remaps,
                provisional_remap: None,
                next_deadline: None,
            };
        };

        let is_remote = self.reachability.is_remote(&location);
        let admission_token = self.reachability.admission_token(&location);
        match self.reader.start_read(folder_path, self.batch_options) {
            Ok(handle) => {
                let id = handle.id();
                self.active_read = Some(ActiveRead {
                    id,
                    generation,
                    target: location.clone(),
                    admitted_at: now,
                    admission_token,
                    handle,
                    stream: StreamBuffer::new(folder_path.to_path_buf(), show_hidden),
                    batches_received: 0,
                    entry_errors: 0,
                    ever_shown_stream: false,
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
                    self.reachability.record_timeout(&location, now);
                }
                self.previous = None;
                let mut remaps = Vec::new();
                if self.listing.folder().is_some() {
                    remaps.push(self.listing.set_folder(None));
                }
                self.phase = PanePhase::Failed(ListingError::from_io(location, &err, is_remote));
                ListingUpdate {
                    changed: true,
                    remaps,
                    provisional_remap: None,
                    next_deadline: None,
                }
            }
        }
    }

    fn poll_read(&mut self, now: Instant) -> (bool, Vec<Remap>, Option<ProvisionalRemap>) {
        let Some(read) = self.active_read.as_mut() else {
            return (false, Vec::new(), None);
        };
        let events = read.handle.take_events();
        if events.is_empty() {
            return (false, Vec::new(), None);
        }

        let expected_id = read.id;
        let expected_gen = read.generation;
        let mut changed = false;
        let mut remaps = Vec::new();
        let mut provisional_remap = None;
        let mut completed = false;

        for event in events {
            if event.id() != expected_id || expected_gen != self.generation {
                self.dropped_stale_events += 1;
                continue;
            }
            match event {
                ReaderEvent::Batch { entries, .. } => {
                    if entries.is_empty() {
                        continue;
                    }
                    let filter_needle = self.filter_needle.as_str();
                    let (
                        target,
                        admitted_at,
                        admission_token,
                        batches_received,
                        total_streamed,
                        visible_count,
                    ) = {
                        let Some(read) = self.active_read.as_mut() else {
                            break;
                        };
                        let (accepted, _newly_visible) =
                            read.stream.push_batch(entries, filter_needle);
                        if accepted > 0 {
                            read.batches_received += 1;
                        }
                        let vis = read.stream.visible_len();
                        if vis > 0 {
                            read.ever_shown_stream = true;
                        }
                        (
                            read.target.clone(),
                            read.admitted_at,
                            read.admission_token,
                            read.batches_received,
                            read.stream.total_len(),
                            vis,
                        )
                    };
                    self.reachability.record_reachable_since(
                        &target,
                        admitted_at,
                        admission_token,
                        now,
                    );

                    // PLAN §3.10: only enter Streaming once at least one usable (visible)
                    // row exists; batches whose entries are all hidden/filtered keep the
                    // Loading stage (and its 150 ms / 2 s progression) intact.
                    if visible_count > 0 {
                        let started_at = match &self.phase {
                            PanePhase::Loading { started_at, .. }
                            | PanePhase::Streaming { started_at, .. } => *started_at,
                            _ => now,
                        };
                        self.phase = PanePhase::Streaming {
                            target,
                            started_at,
                            batches_received,
                            entries_streamed: total_streamed,
                        };
                        changed = true;
                    }
                }
                ReaderEvent::Error { .. } => {
                    if let Some(read) = self.active_read.as_mut() {
                        read.entry_errors += 1;
                    }
                }
                ReaderEvent::Complete { .. } => {
                    completed = true;
                    break;
                }
            }
        }

        if completed && let Some(mut read) = self.active_read.take() {
            let was_streaming = matches!(self.phase, PanePhase::Streaming { .. });
            let target = read.target;
            let is_remote = self.reachability.is_remote(&target);
            match read.handle.take_checked() {
                Some(Ok(entries)) => {
                    self.reachability.record_reachable_since(
                        &target,
                        read.admitted_at,
                        read.admission_token,
                        now,
                    );
                    self.previous = None;
                    if let Some(folder_path) = target.as_folder() {
                        let target_path = folder_path.to_path_buf();
                        // Same-folder refresh/rescan skips set_folder so set_entries produces
                        // path-based Remaps preserving selection and scroll anchor.
                        if self.listing.folder() != Some(target_path.as_path()) {
                            remaps.push(self.listing.set_folder(Some(target_path)));
                            // Empty index: configure it before the single set_entries pass.
                            if self.listing.show_hidden() != read.stream.show_hidden {
                                self.listing.set_show_hidden(read.stream.show_hidden);
                            }
                        }
                    }
                    remaps.push(self.listing.set_entries(entries));
                    // Same folder, different visibility: preserve the path remap and apply
                    // the visibility remap to the new entries, never the outgoing index.
                    if self.listing.show_hidden() != read.stream.show_hidden {
                        remaps.push(self.listing.set_show_hidden(read.stream.show_hidden));
                    }
                    if was_streaming {
                        provisional_remap =
                            Some(ProvisionalRemap::between(&read.stream, &self.listing));
                    }
                    self.phase = PanePhase::Ready {
                        location: target.clone(),
                    };
                    self.begin_watch_registration(&target, now, 1);
                    changed = true;
                }
                Some(Err(err)) => {
                    if is_timeout_or_unreachable_io(&err) {
                        self.reachability.record_timeout(&target, now);
                    }
                    self.previous = None;
                    if self.listing.folder().is_some() {
                        remaps.push(self.listing.set_folder(None));
                    }
                    self.phase = PanePhase::Failed(ListingError::from_io(target, &err, is_remote));
                    changed = true;
                }
                None => {
                    self.previous = None;
                    if self.listing.folder().is_some() {
                        remaps.push(self.listing.set_folder(None));
                    }
                    self.phase = PanePhase::Failed(ListingError::unexpected_stop(target));
                    changed = true;
                }
            }
        }

        (changed, remaps, provisional_remap)
    }

    fn refresh_stream_visibility(&mut self, now: Instant) {
        let needle = self.filter_needle.as_str();
        if let Some(PreviousContent::Incomplete { stream, .. }) = &mut self.previous {
            stream.rebuild_visible(needle);
        }
        let transition = if let Some(read) = &mut self.active_read {
            read.stream.rebuild_visible(needle);
            let visible = read.stream.visible_len();
            match &self.phase {
                PanePhase::Loading { started_at, .. } if visible > 0 => {
                    read.ever_shown_stream = true;
                    Some(VisibilityTransition::ToStreaming {
                        target: read.target.clone(),
                        started_at: *started_at,
                        batches_received: read.batches_received,
                        entries_streamed: read.stream.total_len(),
                    })
                }
                PanePhase::Streaming {
                    target, started_at, ..
                } if visible == 0 => Some(VisibilityTransition::ToLoading {
                    target: target.clone(),
                    started_at: *started_at,
                }),
                _ => None,
            }
        } else {
            None
        };

        match transition {
            Some(VisibilityTransition::ToStreaming {
                target,
                started_at,
                batches_received,
                entries_streamed,
            }) => {
                self.phase = PanePhase::Streaming {
                    target,
                    started_at,
                    batches_received,
                    entries_streamed,
                };
            }
            Some(VisibilityTransition::ToLoading { target, started_at }) => {
                let elapsed = now.saturating_duration_since(started_at);
                if elapsed >= TIMEOUT_AFTER {
                    self.cancel_active_read();
                    self.previous = None;
                    if self.listing.folder().is_some() {
                        self.listing.set_folder(None);
                    }
                    self.reachability.record_timeout(&target, now);
                    self.phase = PanePhase::Failed(ListingError::timed_out(target));
                } else {
                    let stage = if elapsed >= CONNECTING_AFTER {
                        LoadStage::Connecting
                    } else if elapsed >= PROGRESS_LINE_AFTER {
                        LoadStage::ProgressLine
                    } else {
                        LoadStage::Quiet
                    };
                    self.phase = PanePhase::Loading {
                        target,
                        stage,
                        started_at,
                    };
                }
            }
            None => {}
        }
    }

    fn begin_watch_registration(&mut self, location: &Location, now: Instant, attempt: u32) {
        self.reap_abandoned_watches();
        if let Some(pending) = self.pending_watch.take() {
            self.abandon_pending_watch(pending);
        }
        self.active_watch = None;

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

        let periodic_reconcile = !is_remote;
        let initial_entries =
            if periodic_reconcile && self.listing.all().len() <= WATCH_BASELINE_CAP {
                Some(self.listing.all().to_vec())
            } else {
                None
            };
        let options = WatchOptions {
            periodic_reconcile,
            initial_entries,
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
                self.handle_watch_registration_error(location, &err, attempt, now);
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
                self.active_watch = Some(ActiveWatch {
                    generation: pending.generation,
                    handle,
                });
                self.watch_status = WatchStatus::Active;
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
                self.handle_watch_registration_error(&pending.location, &err, pending.attempt, now);
                true
            }
        }
    }

    fn handle_watch_registration_error(
        &mut self,
        location: &Location,
        err: &io::Error,
        attempt: u32,
        now: Instant,
    ) {
        let is_remote = self.reachability.is_remote(location);
        if is_remote && is_timeout_or_unreachable_io(err) {
            self.reachability.record_timeout(location, now);
            self.disconnect_remote(location.clone(), now);
            return;
        }
        self.record_watch_failure(err.to_string(), attempt, now);
    }

    fn disconnect_remote(&mut self, location: Location, now: Instant) {
        self.clear_watch();
        self.phase = PanePhase::Disconnected {
            location,
            since: now,
        };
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
    }

    fn advance_timers(&mut self, now: Instant) -> bool {
        let mut changed = false;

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
                    self.cancel_active_read();
                    self.previous = None;
                    if self.listing.folder().is_some() {
                        self.listing.set_folder(None);
                    }
                    self.reachability.record_timeout(&target, now);
                    self.phase = PanePhase::Failed(ListingError::timed_out(target));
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
                    self.cancel_active_read();
                    self.previous = None;
                    if self.listing.folder().is_some() {
                        self.listing.set_folder(None);
                    }
                    self.reachability.record_timeout(&target, now);
                    self.phase = PanePhase::Failed(ListingError::timed_out(target));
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
            self.abandon_pending_watch(timed_out);
            if generation == self.generation && matches!(self.phase, PanePhase::Ready { .. }) {
                if self.reachability.is_remote(&location) {
                    self.reachability.record_timeout(&location, now);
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

enum VisibilityTransition {
    ToStreaming {
        target: Location,
        started_at: Instant,
        batches_received: usize,
        entries_streamed: usize,
    },
    ToLoading {
        target: Location,
        started_at: Instant,
    },
}
