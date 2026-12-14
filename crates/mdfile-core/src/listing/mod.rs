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
//! - `150 ms..2 s` ([`LoadStage::ProgressLine`]): keep the previous listing visible
//!   and show the thin progress line.
//! - `2 s..15 s` ([`LoadStage::Connecting`]): show `"Connecting to <path>…"` with Cancel.
//! - First usable batch: switch to [`PanePhase::Streaming`] immediately and apply
//!   batches as they arrive so rows are usable before `Complete`.
//! - `Complete`: replace with the complete sorted listing ([`PanePhase::Ready`]) and
//!   start watching for live changes (with periodic reconciliation disabled on remote
//!   folders per PLAN §3.10).
//! - Failure or `15 s` timeout: abandon/cancel the read and enter [`PanePhase::Failed`]
//!   with a plain-language summary, optional system message, and recovery hints.
//! - Network watcher loss while [`PanePhase::Ready`]: keep the last listing in
//!   [`PanePhase::Disconnected`] (dimmed and dated, with Retry).

pub mod real;

#[cfg(test)]
mod tests;

use crate::location::{FolderPath, Location};
use mdshared_app::dirlist::{BatchOptions, Change, Column, Entry, Listing, ReadId, Remap, Sort};
use mdshared_app::dirwatch::Signal;
use std::io;
use std::time::{Duration, Instant};

/// Delay before showing the thin progress line when no usable batch has arrived (PLAN §3.10).
pub const PROGRESS_LINE_AFTER: Duration = Duration::from_millis(150);

/// Delay before showing the "Connecting to … · Cancel" stage (PLAN §3.10).
pub const CONNECTING_AFTER: Duration = Duration::from_secs(2);

/// Deadline after which an unfinished read is abandoned and transitions to an error page (PLAN §3.10).
pub const TIMEOUT_AFTER: Duration = Duration::from_secs(15);

/// Maximum entry count for cloning an initial baseline into a local watcher.
///
/// Above this threshold we skip cloning `Listing::all()` on the UI thread to protect
/// the 100,000-entry listing budget (PLAN §1, S8); the watcher establishes its baseline
/// on its first recovery cycle instead.
const WATCH_BASELINE_CAP: usize = 4_096;

/// Monotonic identifier assigned to each navigation, refresh, or retry of a pane.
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
    /// Disabled on remote/network folders per PLAN §3.10.
    pub periodic_reconcile: bool,
    /// Optional initial listing baseline for local reconciliation.
    pub initial_entries: Option<Vec<Entry>>,
}

/// Handle to an active folder watcher.
pub trait WatchHandle {
    /// Drains settled watcher signals and any attached full-directory snapshot.
    fn take_with_snapshot(&mut self) -> (Vec<Signal>, Option<Vec<Entry>>);
}

/// Factory for starting folder watchers.
pub trait FolderWatcher {
    type Watch: WatchHandle;

    /// Starts watching `path` with `options`.
    fn start_watch(&mut self, path: &FolderPath, options: WatchOptions) -> io::Result<Self::Watch>;
}

/// Seam for the network reachability cache (M1 task 9, `mdfile-core::net`).
///
/// Checked before starting a read and notified when a read succeeds or times out
/// so an offline host can be short-circuited without stalling workers.
pub trait Reachability {
    /// Returns `Some(reason)` if `location` is currently known to be unreachable at `now`.
    fn check(&self, location: &Location, now: Instant) -> Option<String>;

    /// Records that `location` responded at `now`.
    fn record_reachable(&mut self, location: &Location, now: Instant) {
        let _ = (location, now);
    }

    /// Records that `location` timed out at `now`.
    fn record_timeout(&mut self, location: &Location, now: Instant) {
        let _ = (location, now);
    }
}

/// Default reachability implementation that never short-circuits reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlwaysReachable;

impl Reachability for AlwaysReachable {
    fn check(&self, _location: &Location, _now: Instant) -> Option<String> {
        None
    }
}

/// Sub-stage of [`PanePhase::Loading`] before the first usable batch arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStage {
    /// `0..150 ms`: keep previous content with no progress indicator.
    Quiet,
    /// `150 ms..2 s`: keep previous content and show the thin progress line.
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
    /// Builds an error page state from an OS I/O error.
    pub fn from_io(location: Location, err: &io::Error) -> Self {
        let display = location.display_path();
        let is_network = location.is_network();
        let (kind, summary, offer_network_settings, offer_open_in_explorer) = match err.kind() {
            io::ErrorKind::NotFound => (
                ListingErrorKind::NotFound,
                format!("Couldn't find {display}."),
                is_network,
                false,
            ),
            io::ErrorKind::PermissionDenied => (
                ListingErrorKind::PermissionDenied,
                format!("You don't have permission to open {display}."),
                false,
                true,
            ),
            io::ErrorKind::TimedOut => (
                ListingErrorKind::TimedOut,
                format!("Timed out waiting for {display}."),
                true,
                false,
            ),
            _ => (
                ListingErrorKind::Io,
                format!("Couldn't open {display}."),
                is_network,
                false,
            ),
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

/// Current phase of a pane's listing state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanePhase {
    /// No location has been opened yet.
    Idle,
    /// Reading `target`; no usable batch has arrived yet.
    /// Previous content (if any) stays in [`PaneListing::listing`].
    Loading {
        target: Location,
        stage: LoadStage,
        started_at: Instant,
    },
    /// At least one usable batch for `target` has been applied to [`PaneListing::listing`];
    /// waiting for the complete sorted listing.
    Streaming {
        target: Location,
        started_at: Instant,
        batches_received: usize,
        entries_streamed: usize,
    },
    /// Complete sorted listing is displayed and (when supported) watched for live changes.
    Ready { location: Location },
    /// A network share dropped while shown (PLAN §3.10): keeps its last listing,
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

    /// Returns `true` when the thin progress line should be shown
    /// ([`LoadStage::ProgressLine`] or [`PanePhase::Streaming`]).
    pub fn shows_progress_line(&self) -> bool {
        matches!(
            self,
            Self::Loading {
                stage: LoadStage::ProgressLine,
                ..
            } | Self::Streaming { .. }
        )
    }

    /// Returns `true` while a read is in flight ([`PanePhase::Loading`] or [`PanePhase::Streaming`]).
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. } | Self::Streaming { .. })
    }
}

/// Result of a state-machine step (`navigate`, `refresh`, `retry`, `cancel`, `poll`, `tick`).
#[derive(Debug)]
pub struct ListingUpdate {
    /// Whether visible phase or listing rows changed.
    pub changed: bool,
    /// Row remaps produced while updating [`Listing`], in application order.
    pub remaps: Vec<Remap>,
    /// Next instant when [`PaneListing::tick`] or [`PaneListing::poll`] should be called
    /// to advance load-stage timers, or `None` when no timer is active.
    pub next_deadline: Option<Instant>,
}

struct ActiveRead<H> {
    id: ReaderId,
    generation: Generation,
    target: Location,
    handle: H,
    received_batch: bool,
    entry_errors: usize,
}

struct ActiveWatch<W> {
    generation: Generation,
    handle: W,
}

/// A pane's listing model combining `dirlist::Listing`, streaming `FolderRead`,
/// live `DirWatcher`, generation filtering, and PLAN §3.10 load stages.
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
    content_location: Option<Location>,
    listing: Listing,
    active_read: Option<ActiveRead<R::Read>>,
    active_watch: Option<ActiveWatch<W::Watch>>,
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
            content_location: None,
            listing: Listing::new(),
            active_read: None,
            active_watch: None,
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

    /// Returns `true` if a live folder watcher is currently active.
    pub fn is_watching(&self) -> bool {
        self.active_watch.is_some()
    }

    /// Returns the number of stale read or watcher events dropped due to generation mismatch.
    pub fn dropped_stale_events(&self) -> usize {
        self.dropped_stale_events
    }

    /// Returns the current [`PanePhase`].
    pub fn phase(&self) -> &PanePhase {
        &self.phase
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

    /// Returns the location whose entries are currently held in [`Self::listing`].
    ///
    /// During [`PanePhase::Loading`] this remains the previous folder until the first
    /// usable batch or `Complete` of the new folder arrives.
    pub fn content_location(&self) -> Option<&Location> {
        self.content_location.as_ref()
    }

    /// Returns the underlying [`Listing`] of entries.
    pub fn listing(&self) -> &Listing {
        &self.listing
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

    /// Changes the listing sort order and returns the row [`Remap`].
    pub fn set_sort(&mut self, sort: Sort) -> Remap {
        self.listing.set_sort(sort)
    }

    /// Toggles sorting on `column` and returns the row [`Remap`].
    pub fn toggle_sort(&mut self, column: Column) -> Remap {
        self.listing.toggle_sort(column)
    }

    /// Updates the local name filter and returns the row [`Remap`].
    pub fn set_filter(&mut self, filter: &str) -> Remap {
        self.listing.set_filter(filter)
    }

    /// Shows or hides hidden entries and returns the row [`Remap`].
    pub fn set_show_hidden(&mut self, show: bool) -> Remap {
        self.listing.set_show_hidden(show)
    }

    /// Returns the next instant when a load-stage timer will fire, if any.
    pub fn next_deadline(&self) -> Option<Instant> {
        match &self.phase {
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
        }
    }

    /// Navigates the pane to `location`, starting a new generation and streaming read.
    ///
    /// Keeps the previous listing visible during the initial `0..150 ms` quiet window
    /// (and `150 ms..2 s` progress-line window) until the first usable batch or
    /// `Complete` arrives.
    pub fn navigate(&mut self, location: Location, now: Instant) -> ListingUpdate {
        self.start_generation(location, now)
    }

    /// Refreshes the current target location with a new generation.
    pub fn refresh(&mut self, now: Instant) -> ListingUpdate {
        let Some(target) = self.target_location().cloned() else {
            return ListingUpdate {
                changed: false,
                remaps: Vec::new(),
                next_deadline: None,
            };
        };
        self.start_generation(target, now)
    }

    /// Retries loading the current location (from [`PanePhase::Failed`],
    /// [`PanePhase::Disconnected`], or any non-idle state).
    pub fn retry(&mut self, now: Instant) -> ListingUpdate {
        self.refresh(now)
    }

    /// Cancels an in-flight load ([`PanePhase::Loading`] or [`PanePhase::Streaming`]).
    ///
    /// If previous content was still intact (cancelled during `Loading`), restores
    /// [`PanePhase::Ready`] for the previous location and resumes watching it.
    /// Otherwise returns to [`PanePhase::Idle`].
    pub fn cancel(&mut self) -> ListingUpdate {
        if !self.phase.is_loading() {
            return ListingUpdate {
                changed: false,
                remaps: Vec::new(),
                next_deadline: self.next_deadline(),
            };
        }
        let was_loading_without_batches = matches!(self.phase, PanePhase::Loading { .. });
        self.cancel_active_read();
        self.bump_generation();

        let mut remaps = Vec::new();
        if was_loading_without_batches && let Some(prev) = self.content_location.clone() {
            self.start_watch_for(&prev);
            self.phase = PanePhase::Ready { location: prev };
        } else {
            remaps.push(self.listing.set_folder(None));
            self.content_location = None;
            self.phase = PanePhase::Idle;
        }
        ListingUpdate {
            changed: true,
            remaps,
            next_deadline: None,
        }
    }

    /// Advances load-stage timers to `now` without polling I/O handles.
    pub fn tick(&mut self, now: Instant) -> ListingUpdate {
        let changed = self.advance_timers(now);
        ListingUpdate {
            changed,
            remaps: Vec::new(),
            next_deadline: self.next_deadline(),
        }
    }

    /// Drains reader and watcher events and advances load-stage timers to `now`.
    pub fn poll(&mut self, now: Instant) -> ListingUpdate {
        let mut changed = false;
        let mut remaps = Vec::new();

        // 1. Drain events from the active read.
        if self.active_read.is_some() {
            let (read_changed, mut read_remaps) = self.poll_read(now);
            changed |= read_changed;
            remaps.append(&mut read_remaps);
        }

        // 2. Drain events from the active watcher (only when Ready).
        if self.active_watch.is_some() && matches!(self.phase, PanePhase::Ready { .. }) {
            let watch_gen = self
                .active_watch
                .as_ref()
                .map(|w| w.generation)
                .unwrap_or(Generation(0));
            if watch_gen != self.generation {
                self.active_watch = None;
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

        // 3. Advance load-stage timers.
        if self.advance_timers(now) {
            changed = true;
        }

        ListingUpdate {
            changed,
            remaps,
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
            self.active_watch = None;
            if location.is_network() {
                self.phase = PanePhase::Disconnected {
                    location,
                    since: now,
                };
                changed = true;
            } else {
                let reload = self.start_generation(location, now);
                changed |= reload.changed;
                remaps.extend(reload.remaps);
            }
        } else if need_rescan {
            let reload = self.start_generation(location, now);
            changed |= reload.changed;
            remaps.extend(reload.remaps);
        }

        ListingUpdate {
            changed,
            remaps,
            next_deadline: self.next_deadline(),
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

    fn start_generation(&mut self, location: Location, now: Instant) -> ListingUpdate {
        let generation = self.bump_generation();
        self.cancel_active_read();
        self.active_watch = None;

        if let Some(reason) = self.reachability.check(&location, now) {
            self.phase = PanePhase::Failed(ListingError::unreachable(location, reason));
            return ListingUpdate {
                changed: true,
                remaps: Vec::new(),
                next_deadline: None,
            };
        }

        let Some(folder_path) = location.as_folder() else {
            self.phase = PanePhase::Failed(ListingError::unexpected_stop(location));
            return ListingUpdate {
                changed: true,
                remaps: Vec::new(),
                next_deadline: None,
            };
        };

        match self.reader.start_read(folder_path, self.batch_options) {
            Ok(handle) => {
                let id = handle.id();
                self.active_read = Some(ActiveRead {
                    id,
                    generation,
                    target: location.clone(),
                    handle,
                    received_batch: false,
                    entry_errors: 0,
                });
                self.phase = PanePhase::Loading {
                    target: location,
                    stage: LoadStage::Quiet,
                    started_at: now,
                };
            }
            Err(err) => {
                self.phase = PanePhase::Failed(ListingError::from_io(location, &err));
            }
        }

        ListingUpdate {
            changed: true,
            remaps: Vec::new(),
            next_deadline: self.next_deadline(),
        }
    }

    fn poll_read(&mut self, now: Instant) -> (bool, Vec<Remap>) {
        let Some(read) = self.active_read.as_mut() else {
            return (false, Vec::new());
        };
        let events = read.handle.take_events();
        if events.is_empty() {
            return (false, Vec::new());
        }

        let expected_id = read.id;
        let expected_gen = read.generation;
        let mut changed = false;
        let mut remaps = Vec::new();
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
                    let batch_len = entries.len();
                    let (target, is_first_batch) = {
                        let Some(read) = self.active_read.as_mut() else {
                            break;
                        };
                        let first = !read.received_batch;
                        read.received_batch = true;
                        (read.target.clone(), first)
                    };
                    self.reachability.record_reachable(&target, now);

                    if is_first_batch && let Some(folder_path) = target.as_folder() {
                        remaps.push(self.listing.set_folder(Some(folder_path.to_path_buf())));
                        self.content_location = Some(target.clone());
                    }

                    for entry in entries {
                        remaps.push(self.listing.apply(Change::Created(entry)));
                    }

                    let (started_at, prev_batches, prev_entries) = match &self.phase {
                        PanePhase::Loading { started_at, .. } => (*started_at, 0, 0),
                        PanePhase::Streaming {
                            started_at,
                            batches_received,
                            entries_streamed,
                            ..
                        } => (*started_at, *batches_received, *entries_streamed),
                        _ => (now, 0, 0),
                    };
                    self.phase = PanePhase::Streaming {
                        target,
                        started_at,
                        batches_received: prev_batches + 1,
                        entries_streamed: prev_entries + batch_len,
                    };
                    changed = true;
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
            let target = read.target;
            match read.handle.take_checked() {
                Some(Ok(entries)) => {
                    self.reachability.record_reachable(&target, now);
                    if self.content_location.as_ref() != Some(&target)
                        && let Some(folder_path) = target.as_folder()
                    {
                        remaps.push(self.listing.set_folder(Some(folder_path.to_path_buf())));
                        self.content_location = Some(target.clone());
                    }
                    remaps.push(self.listing.set_entries(entries));
                    self.start_watch_for(&target);
                    self.phase = PanePhase::Ready { location: target };
                    changed = true;
                }
                Some(Err(err)) => {
                    self.phase = PanePhase::Failed(ListingError::from_io(target, &err));
                    changed = true;
                }
                None => {
                    self.phase = PanePhase::Failed(ListingError::unexpected_stop(target));
                    changed = true;
                }
            }
        }

        (changed, remaps)
    }

    fn start_watch_for(&mut self, location: &Location) {
        self.active_watch = None;
        let Some(folder_path) = location.as_folder() else {
            return;
        };
        let periodic_reconcile = !location.is_network();
        let initial_entries =
            if periodic_reconcile && self.listing.all().len() <= WATCH_BASELINE_CAP {
                Some(self.listing.all().to_vec())
            } else {
                None
            };
        let options = WatchOptions {
            periodic_reconcile,
            initial_entries,
        };
        if let Ok(handle) = self.watcher.start_watch(folder_path, options) {
            self.active_watch = Some(ActiveWatch {
                generation: self.generation,
                handle,
            });
        }
    }

    fn advance_timers(&mut self, now: Instant) -> bool {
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
                    self.reachability.record_timeout(&target, now);
                    self.phase = PanePhase::Failed(ListingError::timed_out(target));
                    return true;
                }
                let next_stage = if elapsed >= CONNECTING_AFTER {
                    LoadStage::Connecting
                } else if elapsed >= PROGRESS_LINE_AFTER {
                    LoadStage::ProgressLine
                } else {
                    LoadStage::Quiet
                };
                if next_stage != *stage {
                    *stage = next_stage;
                    return true;
                }
                false
            }
            PanePhase::Streaming {
                target, started_at, ..
            } => {
                let elapsed = now.saturating_duration_since(*started_at);
                if elapsed >= TIMEOUT_AFTER {
                    let target = target.clone();
                    self.cancel_active_read();
                    self.reachability.record_timeout(&target, now);
                    self.phase = PanePhase::Failed(ListingError::timed_out(target));
                    return true;
                }
                false
            }
            PanePhase::Idle
            | PanePhase::Ready { .. }
            | PanePhase::Disconnected { .. }
            | PanePhase::Failed(_) => false,
        }
    }
}
