//! Headless app-side branch lifecycle controller for live Tree navigation.
//!
//! This module manages the lifecycle of expanded directory branches beneath a
//! single active Tree root, isolated from [`super::MdfileApp`] plumbing so it
//! can be verified independently. [`live`] is the host: it feeds the active
//! pane in, remembers which folders are open and hands Details owned frames.
//!
//! # Core invariants
//!
//! - **One active root scope**: every branch belongs to a single active root
//!   identified by `(ScopeId, FolderPath, Generation)`. Root navigation,
//!   invalidation, unavailability, drive retirement, leaving Tree view, tab
//!   hiding, or shutdown immediately cancels and drops all branches and bumps
//!   [`ScopeId`].
//! - **Bounded explicit expansion**: branches are created *only* through
//!   explicit [`TreeRuntime::expand`] calls against a visible, committed parent
//!   snapshot — never from lazy tab descriptors and never via an automatic
//!   "Expand all". Expansion is bounded by [`TreeLimits`] (maximum expanded
//!   branches, maximum nesting depth, and maximum concurrent initial loads).
//! - **Zero UI-thread path I/O**: all branch directory reads and watches run
//!   through existing [`PaneListing`] adapters ([`RealPaneListing`] +
//!   [`NetServices`] in production via [`RealBranchFactory`], or deterministic
//!   fakes via [`BranchFactory`] in tests), inheriting `PaneListing`'s
//!   generation filtering, asynchronous watch registration, per-server caps,
//!   30 s reachability quarantine, and no-periodic-remote-polling policies.
//! - **Fail-closed safety**: entries marked `offline`, `placeholder`, or with
//!   any [`ReparseKind`] other than `None`, non-folder entries, and entries
//!   whose native filename is non-UTF-8 / lossy UTF-16 or Win32-ambiguous are
//!   rejected without starting reads or watches (see [`validate`]).
//! - **Stale-completion immunity**: wakes carry [`BranchWake`] (`scope_id`,
//!   `branch_id`) and snapshots are checked against their bound directory path.
//!   Completions for collapsed, replaced, or retired roots/branches/drives are
//!   dropped and never applied.
//!
//! # Host integration pattern
//!
//! 1. Keep the controller synchronized with the active pane's root listing via
//!    [`TreeRuntime::sync_root_pane`] (or [`TreeRuntime::sync_root`]) whenever
//!    the root pane updates, navigates, refreshes, or changes sort/filter/hidden.
//! 2. On explicit user expand/collapse/retry, call [`TreeRuntime::expand_for_pane`],
//!    [`TreeRuntime::collapse`], or [`TreeRuntime::retry_branch`].
//! 3. On a branch wake message (`BranchWake`), call [`TreeRuntime::poll_wake`];
//!    on timer deadlines ([`TreeRuntime::next_deadline`]), call
//!    [`TreeRuntime::tick`] or [`TreeRuntime::poll`].
//! 4. On focus gain / reconnect, call [`TreeRuntime::recover_remote`]; on F5,
//!    call [`TreeRuntime::refresh_visible`]; on drive topology updates, call
//!    [`TreeRuntime::drives_changed`] *before* polling reads or watches.
//! 5. On leaving Tree view, hiding the tab, or shutting down, call
//!    [`TreeRuntime::leave_tree`], [`TreeRuntime::hide_tab`], or
//!    [`TreeRuntime::shutdown`].
//! 6. Build a flat view over the root and all ready/loading/failed branches with
//!    [`TreeRuntime::projection_for_pane`] (or [`TreeRuntime::projection`]),
//!    preserving each directory's independent sort order and supporting
//!    [`Projection::remap_row`] / [`Projection::remap_anchor`].
//!
//! # API limitations
//!
//! - **Native path encoding**: [`FolderPath`] stores path segments as UTF-8
//!   `String` values, so directory names containing unpaired UTF-16 surrogates
//!   (Windows) or non-UTF-8 bytes (Unix) cannot be represented in `FolderPath`
//!   without lossy replacement (`U+FFFD`). Rather than silently targeting a
//!   different folder, expansion fails closed with
//!   [`IneligibleReason::LossyNativeName`] and starts no I/O.

mod live;
mod validate;
pub(super) use live::{Folders, Live};

#[cfg(test)]
mod harness;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdfile_core::listing::{
    CompactView, FolderReader, FolderWatcher, Generation, ListingErrorKind, LoadStage, PaneListing,
    PanePhase, Reachability, ReaderId, WatchStatus,
    real::{
        HeldReads, RealFolderReader, RealFolderWatcher, RealPaneListing, real_pane_listing_held,
    },
};
use mdfile_core::location::{FolderPath, Location};
use mdfile_core::net::{NetServices, ReachabilityCache};
use mdfile_core::sidebar::DriveUpdate;
use mdfile_core::treelist::{Branch, ListingSource, Projection};
use mdshared_app::dirlist::BatchOptions;

pub(crate) use validate::IneligibleReason;
use validate::{ValidatedChild, lookup_and_validate_child, source_matches_directory};

const DISCONNECTED_STATUS_TEXT: &str = "Connection lost.";
const BINDING_MISMATCH_TEXT: &str = "Folder listing did not match the requested directory.";

/// Default batch cap for branch reads, matching `app/tabs.rs::install_pane`.
const DEFAULT_BRANCH_BATCH_MAX_ENTRIES: usize = 4096;

/// A share admits two blocking operations at once, across every tab and the
/// address bar. A branch refused by a full lane waits its turn this long.
/// The limit is also how long reads wait for a closed folder's stuck worker.
const BUSY_RETRY: Duration = Duration::from_millis(200);
const BUSY_LIMIT: Duration = Duration::from_secs(15);

/// Monotonic identifier for one active Tree root scope.
///
/// Bumped on every root activation, root replacement, navigation, drive
/// retirement, leaving Tree view, tab hiding, and shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ScopeId(u64);

impl ScopeId {
    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

/// Monotonic identifier for one expanded branch instance.
///
/// Re-expanding the same path after collapse or invalidation always allocates
/// a fresh [`BranchId`] so late wakes or completions from the retired instance
/// can never target the replacement branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct BranchId(u64);

impl BranchId {
    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

/// Token delivered through the host wake callback when a branch worker has
/// events or timer work to drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BranchWake {
    pub(crate) scope_id: ScopeId,
    pub(crate) branch_id: BranchId,
}

/// Configurable bounds enforcing bounded explicit expansion work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TreeLimits {
    /// Maximum number of simultaneously tracked expanded branches (live + queued).
    pub(crate) max_expanded_branches: usize,
    /// Maximum expansion depth beneath root (`1` = direct children of root).
    pub(crate) max_depth: usize,
    /// Maximum number of branches simultaneously performing an initial foreground read.
    pub(crate) max_concurrent_loads: usize,
}

/// Every open folder holds one of the 64 folder watches that the toolkit allows
/// the whole process, and a second one while its watch is renewed every 30 s.
/// 24 leaves at least 16 for the pane itself and other tabs.
const MAX_OPEN_FOLDERS: usize = 24;

impl Default for TreeLimits {
    fn default() -> Self {
        Self {
            max_expanded_branches: MAX_OPEN_FOLDERS,
            max_depth: 16,
            max_concurrent_loads: 4,
        }
    }
}

/// Root pane phase as observed by [`TreeRuntime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootPhase {
    /// Root has a committed Ready snapshot; branches may be expanded, watched, and projected.
    Ready,
    /// Remote root lost its connection while retaining its last committed snapshot.
    /// No new expansions are armed while disconnected; existing ready branches remain
    /// projectable until recovery or retirement.
    Disconnected,
    /// Root is Idle, Loading (including Quiet), Streaming, or Failed (including DriveChanged).
    Unavailable,
}

/// Borrowed view of the active pane's root listing passed into [`TreeRuntime`].
pub(crate) struct RootSnapshot<'a> {
    pub(crate) folder: &'a FolderPath,
    pub(crate) generation: Generation,
    pub(crate) phase: RootPhase,
    pub(crate) view: CompactView,
    pub(crate) source: Option<&'a dyn ListingSource>,
    /// Every read of this root and its branches takes one of the server's permits.
    pub(crate) share: bool,
    /// The root's own read in progress on a share.
    pub(crate) share_read: Option<ReaderId>,
}

impl<'a> RootSnapshot<'a> {
    /// Extracts a [`RootSnapshot`] from a [`PaneListing`].
    ///
    /// Returns `None` when the pane is `Idle`, `Loading` (even during `Quiet`),
    /// `Streaming`, or `Failed` so the controller never binds branches to an
    /// uncommitted, provisional, or failed root.
    pub(crate) fn from_pane<R, W, C>(pane: &'a PaneListing<R, W, C>) -> Option<Self>
    where
        R: FolderReader,
        W: FolderWatcher,
        C: Reachability,
    {
        let (location, phase) = match pane.phase() {
            PanePhase::Ready { location } => (location, RootPhase::Ready),
            PanePhase::Disconnected { location, .. } => (location, RootPhase::Disconnected),
            PanePhase::Idle
            | PanePhase::Loading { .. }
            | PanePhase::Streaming { .. }
            | PanePhase::Failed(_) => return None,
        };
        let folder = location.as_folder()?;
        let source = pane.listing().map(|snap| snap as &dyn ListingSource)?;
        let view = CompactView {
            sort: pane.sort(),
            show_hidden: pane.show_hidden(),
            filter: pane.filter().to_owned(),
        };
        Some(Self {
            folder,
            generation: pane.generation(),
            phase,
            view,
            source: Some(source),
            share: pane.is_remote(),
            share_read: pane.active_read_id().filter(|_| pane.is_remote()),
        })
    }
}

/// Typed reason an explicit expansion request was refused without starting I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpandReject {
    /// Controller has been shut down.
    Shutdown,
    /// No active, bound Tree root scope exists.
    NoActiveRoot,
    /// Root is disconnected; wait for explicit recovery before arming children.
    RootDisconnected,
    /// The target's parent is not the root and not a currently Ready expanded branch.
    ParentNotVisible,
    /// The target path is not present as a visible entry in its parent snapshot.
    NotVisibleInParent,
    /// Expanding this folder would exceed [`TreeLimits::max_depth`].
    MaxDepthReached,
    /// Expanding this folder would exceed [`TreeLimits::max_expanded_branches`]
    /// (or `max_concurrent_loads == 0`).
    MaxBranchesReached,
    /// Target entry failed safety, kind, attribute, or native-component validation.
    Ineligible(IneligibleReason),
}

/// Result of an explicit [`TreeRuntime::expand`] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpandOutcome {
    /// Branch admitted. When `queued` is true, it waits in the bounded load
    /// queue (`Branch::Loading`) until an initial-load slot frees.
    Expanded { branch_id: BranchId, queued: bool },
    /// Path is already expanded in the active root scope.
    AlreadyExpanded(BranchId),
    /// Request refused cleanly with zero reads/watches started.
    Rejected(ExpandReject),
}

/// Result of an explicit [`TreeRuntime::retry_branch`] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryOutcome {
    /// Retry admitted (either started immediately or queued under load cap).
    Retried { branch_id: BranchId, queued: bool },
    /// No expanded branch exists for that path.
    NotFound,
    /// Branch is not in a retryable (`Failed` or `Disconnected`) state.
    NotRetryable,
    /// Branch could not be retried (shutdown, retired, or no longer eligible).
    Rejected(ExpandReject),
}

/// Typed failure classification for an expanded branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BranchFailureKind {
    /// Failure reported by [`PaneListing`] (not found, access denied, timeout,
    /// unreachable, busy, drive changed, or generic I/O).
    Listing(ListingErrorKind),
    /// A completed snapshot's bound directory did not match the branch path.
    BindingMismatch,
}

/// Typed failure payload surfaced for a failed branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchFailure {
    pub(crate) kind: BranchFailureKind,
    pub(crate) summary: String,
}

/// Observable lifecycle state of one expanded branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BranchStatus {
    /// Explicitly expanded, waiting for a bounded initial-load slot.
    Queued,
    /// Initial foreground read in progress (before usable batches arrive).
    Loading { stage: LoadStage },
    /// Initial foreground read is streaming batches; projected as `Branch::Loading`
    /// until the complete sorted snapshot is committed.
    Streaming,
    /// Committed snapshot is mounted and watched (if supported).
    Ready,
    /// Remote branch lost its connection; descendants have been dropped.
    Disconnected { since: Instant },
    /// Branch load or refresh failed; descendants have been dropped.
    Failed(BranchFailure),
}

/// Summary returned by [`TreeRuntime`] step operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeUpdate {
    /// Whether root binding, branch membership, branch status, or snapshots changed.
    pub(crate) changed: bool,
    /// Number of branches cancelled and dropped during this step.
    pub(crate) pruned_branches: usize,
    /// Number of branch reads started (including promoted queued branches).
    pub(crate) started_branches: usize,
    /// Earliest timer deadline across all live branches (or `Some(now)` when
    /// queued loads can be promoted immediately).
    pub(crate) next_deadline: Option<Instant>,
}

/// Diagnostic counters for auditing stale wake drops and safety rejections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeStats {
    pub(crate) dropped_stale_wakes: usize,
    pub(crate) binding_mismatches: usize,
}

/// Injectable factory constructing per-branch [`PaneListing`] instances.
///
/// Production code uses [`RealBranchFactory`], which delegates directly to
/// [`real_pane_listing_held`] and the process-wide [`NetServices`]. Tests inject a
/// deterministic fake factory with fake readers, fake watchers, and fake wakes.
pub(crate) trait BranchFactory {
    type Reader: FolderReader;
    type Watcher: FolderWatcher;
    type Reachability: Reachability;

    fn create_branch(
        &mut self,
        wake: BranchWake,
    ) -> PaneListing<Self::Reader, Self::Watcher, Self::Reachability>;

    /// Reads of these branches that hold a permit of `folder`'s server,
    /// cancelled ones included until their worker ends. That end wakes the
    /// branch it belonged to.
    fn reads_held(&self, folder: &FolderPath) -> Vec<ReaderId>;
}

/// Production [`BranchFactory`] wired to [`real_pane_listing_held`] and shared [`NetServices`].
pub(crate) struct RealBranchFactory {
    net: NetServices,
    held: HeldReads,
    batch_options: BatchOptions,
    on_wake: Arc<dyn Fn(BranchWake) + Send + Sync>,
}

impl RealBranchFactory {
    pub(crate) fn new(
        net: NetServices,
        on_wake: impl Fn(BranchWake) + Send + Sync + 'static,
    ) -> Self {
        Self {
            net,
            held: HeldReads::default(),
            batch_options: BatchOptions::new().with_max_entries(DEFAULT_BRANCH_BATCH_MAX_ENTRIES),
            on_wake: Arc::new(on_wake),
        }
    }

    pub(crate) fn with_batch_options(mut self, options: BatchOptions) -> Self {
        self.batch_options = options;
        self
    }

    pub(crate) fn net(&self) -> &NetServices {
        &self.net
    }
}

impl BranchFactory for RealBranchFactory {
    type Reader = RealFolderReader;
    type Watcher = RealFolderWatcher;
    type Reachability = ReachabilityCache;

    fn create_branch(&mut self, wake: BranchWake) -> RealPaneListing {
        let on_wake = Arc::clone(&self.on_wake);
        let mut pane = real_pane_listing_held(&self.net, self.held.clone(), move || on_wake(wake));
        pane.set_batch_options(self.batch_options);
        pane
    }

    fn reads_held(&self, folder: &FolderPath) -> Vec<ReaderId> {
        let server = self.net.reachability().server_key_for_folder(folder);
        server.map_or_else(Vec::new, |server| self.held.reads(&server))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refresh {
    Visible,
    Remote,
    /// The branch asked for it: catch-up, reconnect, a live change or a retry.
    Due,
}

/// Production Tree branch runtime backed by [`RealPaneListing`] and [`NetServices`].
pub(crate) type RealTreeRuntime = TreeRuntime<RealBranchFactory>;

struct Abandoned {
    read: ReaderId,
    /// The Tree it was read for, which tells the server.
    root: FolderPath,
    until: Instant,
}

struct ActiveRoot {
    scope_id: ScopeId,
    folder: FolderPath,
    native_path: PathBuf,
    generation: Generation,
    phase: RootPhase,
    view: CompactView,
    share: bool,
    share_read: Option<ReaderId>,
}

enum BranchState<R, W, C>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    /// Admitted by explicit `expand`, waiting for an initial-load slot.
    Queued,
    /// Backed by a live [`PaneListing`] (loading, streaming, ready, disconnected, or failed).
    Live {
        pane: Box<PaneListing<R, W, C>>,
        /// Last generation observed in `PanePhase::Ready`; detects generation
        /// bumps (e.g. local `Signal::Lost` triggering `refresh`) so descendants
        /// are never carried across directory incarnations.
        ready_generation: Option<Generation>,
    },
    /// Rejected because a completed snapshot's bound directory did not match
    /// this branch's path. The mispaired [`PaneListing`] (and its watch/read)
    /// has already been cancelled and dropped.
    BindingMismatch,
}

struct BranchSlot<R, W, C>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    id: BranchId,
    folder: FolderPath,
    native_path: PathBuf,
    parent_path: PathBuf,
    depth: usize,
    state: BranchState<R, W, C>,
    /// Bumped when the projected rows or message of this branch may differ.
    revision: u64,
    /// First refusal by a full server lane. Bounds how long it stays queued.
    busy_since: Option<Instant>,
}

impl<R, W, C> BranchSlot<R, W, C>
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    fn is_initial_load(&self) -> bool {
        matches!(
            &self.state,
            BranchState::Live { pane, .. } if pane.phase().is_loading()
        )
    }

    fn is_waiting_for_watch_slot(&self) -> bool {
        matches!(
            &self.state,
            BranchState::Live { pane, .. }
                if matches!(pane.watch_status(), WatchStatus::WaitingForSlot { .. })
        )
    }

    fn ready_source(&self) -> Option<&dyn ListingSource> {
        let BranchState::Live { pane, .. } = &self.state else {
            return None;
        };
        if !matches!(pane.phase(), PanePhase::Ready { .. }) {
            return None;
        }
        let snap = pane.listing()?;
        if !source_matches_directory(snap, &self.native_path) {
            return None;
        }
        Some(snap as &dyn ListingSource)
    }

    fn status(&self) -> BranchStatus {
        match &self.state {
            BranchState::Queued => BranchStatus::Queued,
            BranchState::BindingMismatch => BranchStatus::Failed(BranchFailure {
                kind: BranchFailureKind::BindingMismatch,
                summary: BINDING_MISMATCH_TEXT.to_owned(),
            }),
            BranchState::Live { pane, .. } => match pane.phase() {
                PanePhase::Idle => BranchStatus::Loading {
                    stage: LoadStage::Quiet,
                },
                PanePhase::Loading { stage, .. } => BranchStatus::Loading { stage: *stage },
                PanePhase::Streaming { .. } => BranchStatus::Streaming,
                PanePhase::Ready { .. } => {
                    if self.ready_source().is_some() {
                        BranchStatus::Ready
                    } else {
                        BranchStatus::Failed(BranchFailure {
                            kind: BranchFailureKind::BindingMismatch,
                            summary: BINDING_MISMATCH_TEXT.to_owned(),
                        })
                    }
                }
                PanePhase::Disconnected { since, .. } => {
                    BranchStatus::Disconnected { since: *since }
                }
                PanePhase::Failed(err) => BranchStatus::Failed(BranchFailure {
                    kind: BranchFailureKind::Listing(err.kind),
                    summary: err.summary.clone(),
                }),
            },
        }
    }

    fn read_due(&self) -> Option<Instant> {
        match &self.state {
            BranchState::Live { pane, .. } => pane.read_due(),
            _ => None,
        }
    }

    fn projection_branch(&self) -> Branch<'_> {
        match &self.state {
            BranchState::Queued => Branch::Loading,
            BranchState::BindingMismatch => Branch::Failed(BINDING_MISMATCH_TEXT),
            BranchState::Live { pane, .. } => match pane.phase() {
                PanePhase::Ready { .. } => match self.ready_source() {
                    Some(source) => Branch::Listed(source),
                    None => Branch::Failed(BINDING_MISMATCH_TEXT),
                },
                PanePhase::Idle | PanePhase::Loading { .. } | PanePhase::Streaming { .. } => {
                    Branch::Loading
                }
                PanePhase::Disconnected { .. } => Branch::Failed(DISCONNECTED_STATUS_TEXT),
                PanePhase::Failed(err) => Branch::Failed(err.summary.as_str()),
            },
        }
    }

    fn cancel_and_prepare_drop(&mut self, now: Instant) {
        if let BranchState::Live { pane, .. } = &mut self.state {
            // Explicitly triggers ReadHandle::cancel() and PendingWatch::cancel()
            // even for generic/test handles that do not cancel on Drop.
            let _ = pane.suspend_reads(now);
        }
    }
}

/// What a branch shows apart from its rows, which announce themselves in remaps.
fn presentation<R, W, C>(
    pane: &PaneListing<R, W, C>,
) -> (std::mem::Discriminant<PanePhase>, bool, bool)
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    (
        std::mem::discriminant(pane.phase()),
        pane.refresh_error().is_some(),
        pane.view_error().is_some(),
    )
}

fn refused_as_busy<R, W, C>(pane: &PaneListing<R, W, C>) -> bool
where
    R: FolderReader,
    W: FolderWatcher,
    C: Reachability,
{
    matches!(pane.phase(), PanePhase::Failed(e) if e.kind == ListingErrorKind::Busy)
}

type FactoryBranch<F> = BranchSlot<
    <F as BranchFactory>::Reader,
    <F as BranchFactory>::Watcher,
    <F as BranchFactory>::Reachability,
>;

/// Headless branch lifecycle controller for one active Tree pane.
pub(crate) struct TreeRuntime<F: BranchFactory> {
    factory: F,
    limits: TreeLimits,
    next_scope_id: u64,
    next_branch_id: u64,
    root: Option<ActiveRoot>,
    /// Retired `(FolderPath, Generation)` recorded when `drives_changed`
    /// tears down the active root scope, preventing a stale `RootSnapshot`
    /// captured before `root_pane.drives_changed()` from re-binding the old
    /// drive incarnation.
    retired_root: Option<(FolderPath, Generation)>,
    /// Expanded branches keyed by canonical `FolderPath::to_path_buf()`.
    /// `BTreeMap` keeps iteration and reconciliation deterministic.
    branches: BTreeMap<PathBuf, FactoryBranch<F>>,
    /// Reverse lookup for O(log n) wake routing by [`BranchId`].
    id_to_path: BTreeMap<BranchId, PathBuf>,
    /// Branches waiting for their first read, in the order they were opened.
    load_queue: VecDeque<BranchId>,
    /// Open branches still to read again. Branches on a share never start a
    /// read themselves.
    refresh_queue: VecDeque<(BranchId, Refresh)>,
    /// The server refused a read or is quarantined. Nothing starts before.
    retry_at: Option<Instant>,
    /// When [`Self::schedule`] has something to do without any other event.
    due_at: Option<Instant>,
    /// The root went from one share read straight into the next, so one branch
    /// read may go beside it.
    branch_turn: bool,
    /// Reads that no open folder waits for but whose worker still holds a
    /// permit, and when we give up on each. They outlive the scope: the worker
    /// does not end because another tab is in front.
    abandoned: Vec<Abandoned>,
    shutdown: bool,
    stats: TreeStats,
}

impl RealTreeRuntime {
    /// Constructs a production Tree runtime using [`RealPaneListing`] and the
    /// shared process-wide [`NetServices`].
    pub(crate) fn new(
        net: NetServices,
        limits: TreeLimits,
        on_wake: impl Fn(BranchWake) + Send + Sync + 'static,
    ) -> Self {
        Self::with_factory(RealBranchFactory::new(net, on_wake), limits)
    }
}

impl<F: BranchFactory> TreeRuntime<F> {
    /// Constructs a Tree runtime with an injectable [`BranchFactory`].
    pub(crate) fn with_factory(factory: F, limits: TreeLimits) -> Self {
        Self {
            factory,
            limits,
            next_scope_id: 1,
            next_branch_id: 1,
            root: None,
            retired_root: None,
            branches: BTreeMap::new(),
            id_to_path: BTreeMap::new(),
            load_queue: VecDeque::new(),
            refresh_queue: VecDeque::new(),
            retry_at: None,
            due_at: None,
            branch_turn: false,
            abandoned: Vec::new(),
            shutdown: false,
            stats: TreeStats::default(),
        }
    }

    pub(crate) fn limits(&self) -> TreeLimits {
        self.limits
    }

    /// Applies to loads and refreshes started from now on.
    pub(crate) fn set_load_limit(&mut self, limit: usize) {
        self.limits.max_concurrent_loads = limit;
    }

    pub(crate) fn factory(&self) -> &F {
        &self.factory
    }

    pub(crate) fn factory_mut(&mut self) -> &mut F {
        &mut self.factory
    }

    pub(crate) fn stats(&self) -> TreeStats {
        self.stats
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.shutdown && self.root.is_some()
    }

    pub(crate) fn scope_id(&self) -> Option<ScopeId> {
        self.root.as_ref().map(|r| r.scope_id)
    }

    pub(crate) fn active_root(&self) -> Option<(&FolderPath, Generation)> {
        self.root.as_ref().map(|r| (&r.folder, r.generation))
    }

    pub(crate) fn branch_count(&self) -> usize {
        self.branches.len()
    }

    pub(crate) fn live_branch_count(&self) -> usize {
        self.branches
            .values()
            .filter(|b| matches!(b.state, BranchState::Live { .. }))
            .count()
    }

    pub(crate) fn queued_branch_count(&self) -> usize {
        self.branches
            .values()
            .filter(|b| matches!(b.state, BranchState::Queued))
            .count()
    }

    pub(crate) fn active_initial_loads(&self) -> usize {
        self.branches
            .values()
            .filter(|b| b.is_initial_load())
            .count()
    }

    pub(crate) fn branch_id(&self, path: &Path) -> Option<BranchId> {
        self.branches.get(path).map(|b| b.id)
    }

    pub(crate) fn branch_status(&self, path: &Path) -> Option<BranchStatus> {
        self.branches.get(path).map(BranchSlot::status)
    }

    pub(crate) fn branch_watch_status(&self, path: &Path) -> Option<&WatchStatus> {
        match &self.branches.get(path)?.state {
            BranchState::Live { pane, .. } => Some(pane.watch_status()),
            BranchState::Queued | BranchState::BindingMismatch => None,
        }
    }

    /// Earliest timer deadline across all live branches and the scheduler.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if self.shutdown || self.root.is_none() {
            return None;
        }
        let branch_min = self
            .branches
            .values()
            .filter_map(|slot| match &slot.state {
                BranchState::Live { pane, .. } => pane.next_deadline(),
                BranchState::Queued | BranchState::BindingMismatch => None,
            })
            .min();
        [branch_min, self.due_at].into_iter().flatten().min()
    }

    /// Synchronizes the controller with the active pane's root [`PaneListing`].
    pub(crate) fn sync_root_pane<RR, WW, CC>(
        &mut self,
        root_pane: Option<&PaneListing<RR, WW, CC>>,
        now: Instant,
    ) -> TreeUpdate
    where
        RR: FolderReader,
        WW: FolderWatcher,
        CC: Reachability,
    {
        let snapshot = root_pane.and_then(RootSnapshot::from_pane);
        self.sync_root(snapshot.as_ref(), now)
    }

    /// Synchronizes the controller with a [`RootSnapshot`].
    ///
    /// - If `root` is `None`, `Unavailable`, missing a `source`, or has a
    ///   mismatched bound directory: cancels and drops all branches and clears
    ///   the active root scope.
    /// - If `(folder, generation)` changed: cancels and drops all branches,
    ///   allocates a new [`ScopeId`], and binds the new root with zero expanded
    ///   branches.
    /// - If `(folder, generation)` is unchanged (same-generation watch refresh,
    ///   view change, or `Ready` <-> `Disconnected` transition): propagates
    ///   sort/filter/show_hidden updates and reconciles all expanded branches
    ///   top-down against the refreshed snapshots, cancelling and dropping any
    ///   branch whose folder disappeared or became ineligible.
    pub(crate) fn sync_root(
        &mut self,
        root: Option<&RootSnapshot<'_>>,
        now: Instant,
    ) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }

        let valid_root = root.and_then(|r| {
            if r.phase == RootPhase::Unavailable {
                return None;
            }
            let source = r.source?;
            let native_path = r.folder.to_path_buf();
            if !source_matches_directory(source, &native_path) {
                return None;
            }
            Some((r, source, native_path))
        });

        let Some((root_snap, root_source, native_path)) = valid_root else {
            return self.clear_scope(now);
        };

        if self
            .retired_root
            .as_ref()
            .is_some_and(|(folder, generation)| {
                folder == root_snap.folder && *generation == root_snap.generation
            })
        {
            return self.clear_scope(now);
        }

        let same_root = self.root.as_ref().is_some_and(|active| {
            active.folder == *root_snap.folder && active.generation == root_snap.generation
        });

        if !same_root {
            self.retired_root = None;
            let mut update = self.clear_scope(now);
            let scope_id = self.alloc_scope_id();
            self.root = Some(ActiveRoot {
                scope_id,
                folder: root_snap.folder.clone(),
                native_path,
                generation: root_snap.generation,
                phase: root_snap.phase,
                view: root_snap.view.clone(),
                share: root_snap.share,
                share_read: root_snap.share_read,
            });
            self.branch_turn = false;
            update.changed = true;
            update.next_deadline = self.next_deadline();
            return update;
        }

        let mut changed = false;
        if let Some(active) = self.root.as_mut() {
            active.share = root_snap.share;
            let last = std::mem::replace(&mut active.share_read, root_snap.share_read);
            if root_snap.share_read.is_none() {
                self.branch_turn = false;
            } else if last.is_some() && last != root_snap.share_read {
                self.branch_turn = true;
            }
            if active.phase != root_snap.phase {
                active.phase = root_snap.phase;
                changed = true;
            }
            if active.view != root_snap.view {
                let old_view = active.view.clone();
                active.view = root_snap.view.clone();
                self.propagate_view_change(&old_view, &root_snap.view, now);
                changed = true;
            }
        }

        let pruned = self.reconcile_hierarchy(root_source, now);
        if pruned > 0 {
            changed = true;
        }
        let (started, refreshed) = self.schedule(root_source, now);
        changed |= started > 0 || refreshed;

        TreeUpdate {
            changed,
            pruned_branches: pruned,
            started_branches: started,
            next_deadline: self.next_deadline(),
        }
    }

    /// Explicitly expands `target_path` beneath the active root [`PaneListing`].
    pub(crate) fn expand_for_pane<RR, WW, CC>(
        &mut self,
        root_pane: &PaneListing<RR, WW, CC>,
        target_path: &Path,
        now: Instant,
    ) -> ExpandOutcome
    where
        RR: FolderReader,
        WW: FolderWatcher,
        CC: Reachability,
    {
        let Some(root_snap) = RootSnapshot::from_pane(root_pane) else {
            let _ = self.sync_root(None, now);
            return ExpandOutcome::Rejected(if self.shutdown {
                ExpandReject::Shutdown
            } else {
                ExpandReject::NoActiveRoot
            });
        };
        self.expand(&root_snap, target_path, now)
    }

    /// Explicitly expands one visible folder beneath the active root or a Ready
    /// expanded parent branch.
    ///
    /// Performs zero filesystem I/O: validates the target strictly against its
    /// parent's committed [`ListingSource`] snapshot and enforces [`TreeLimits`].
    pub(crate) fn expand(
        &mut self,
        root: &RootSnapshot<'_>,
        target_path: &Path,
        now: Instant,
    ) -> ExpandOutcome {
        if self.shutdown {
            return ExpandOutcome::Rejected(ExpandReject::Shutdown);
        }

        let _ = self.sync_root(Some(root), now);

        let Some(active) = self.root.as_ref() else {
            return ExpandOutcome::Rejected(ExpandReject::NoActiveRoot);
        };
        if active.phase != RootPhase::Ready {
            return ExpandOutcome::Rejected(ExpandReject::RootDisconnected);
        }
        let Some(root_source) = root.source else {
            return ExpandOutcome::Rejected(ExpandReject::NoActiveRoot);
        };

        if target_path.components().any(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        }) {
            return ExpandOutcome::Rejected(ExpandReject::Ineligible(
                IneligibleReason::UnsafeComponent,
            ));
        }
        let Some(parent_path) = target_path.parent() else {
            return ExpandOutcome::Rejected(ExpandReject::Ineligible(
                IneligibleReason::UnsafeComponent,
            ));
        };

        // Resolve the parent (must be either the active root or an already-Ready branch).
        let (parent_folder, parent_native, parent_source, depth): (
            FolderPath,
            PathBuf,
            &dyn ListingSource,
            usize,
        ) = if parent_path == active.native_path.as_path() {
            (
                active.folder.clone(),
                active.native_path.clone(),
                root_source,
                1,
            )
        } else if let Some(parent_branch) = self.branches.get(parent_path) {
            let Some(source) = parent_branch.ready_source() else {
                return ExpandOutcome::Rejected(ExpandReject::ParentNotVisible);
            };
            (
                parent_branch.folder.clone(),
                parent_branch.native_path.clone(),
                source,
                parent_branch.depth + 1,
            )
        } else {
            return ExpandOutcome::Rejected(ExpandReject::ParentNotVisible);
        };

        // Validate visibility, kind, attributes, and lossless/safe native component.
        let validated = match lookup_and_validate_child(
            &parent_folder,
            &parent_native,
            parent_source,
            target_path,
        ) {
            Ok(Some(child)) => child,
            Ok(None) => return ExpandOutcome::Rejected(ExpandReject::NotVisibleInParent),
            Err(reason) => return ExpandOutcome::Rejected(ExpandReject::Ineligible(reason)),
        };

        if let Some(existing) = self.branches.get(&validated.native_path) {
            return ExpandOutcome::AlreadyExpanded(existing.id);
        }

        if depth > self.limits.max_depth {
            return ExpandOutcome::Rejected(ExpandReject::MaxDepthReached);
        }
        if self.branches.len() >= self.limits.max_expanded_branches
            || self.limits.max_concurrent_loads == 0
        {
            return ExpandOutcome::Rejected(ExpandReject::MaxBranchesReached);
        }

        let (branch_id, queued) =
            self.admit_branch(validated, parent_native, depth, root_source, now);
        ExpandOutcome::Expanded { branch_id, queued }
    }

    /// Explicitly collapses `target_path` and immediately cancels and drops all
    /// of its descendants (both live and queued).
    pub(crate) fn collapse(&mut self, target_path: &Path, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        let Some(canonical) = self
            .branches
            .get(target_path)
            .map(|slot| slot.native_path.clone())
        else {
            return TreeUpdate {
                changed: false,
                pruned_branches: 0,
                started_branches: 0,
                next_deadline: self.next_deadline(),
            };
        };

        let pruned = self.drop_subtree(&canonical, now);
        self.schedule_soon(now);
        TreeUpdate {
            changed: pruned > 0,
            pruned_branches: pruned,
            started_branches: 0,
            next_deadline: self.next_deadline(),
        }
    }

    /// Collapses every expanded branch while keeping the active root scope bound.
    pub(crate) fn collapse_all(&mut self, now: Instant) -> TreeUpdate {
        if self.shutdown || self.branches.is_empty() {
            return TreeUpdate {
                changed: false,
                pruned_branches: 0,
                started_branches: 0,
                next_deadline: self.next_deadline(),
            };
        }
        let pruned = self.drop_all_branches(now);
        TreeUpdate {
            changed: pruned > 0,
            pruned_branches: pruned,
            started_branches: 0,
            next_deadline: self.next_deadline(),
        }
    }

    /// Explicitly retries a `Failed` or `Disconnected` branch after re-verifying
    /// that its folder is still visible and eligible in its parent snapshot.
    pub(crate) fn retry_branch(
        &mut self,
        root: &RootSnapshot<'_>,
        target_path: &Path,
        now: Instant,
    ) -> RetryOutcome {
        if self.shutdown {
            return RetryOutcome::Rejected(ExpandReject::Shutdown);
        }
        let _ = self.sync_root(Some(root), now);

        let Some((root_folder, root_native, root_phase)) = self
            .root
            .as_ref()
            .map(|r| (r.folder.clone(), r.native_path.clone(), r.phase))
        else {
            return RetryOutcome::Rejected(ExpandReject::NoActiveRoot);
        };
        if root_phase != RootPhase::Ready {
            return RetryOutcome::Rejected(ExpandReject::RootDisconnected);
        }
        let Some(root_source) = root.source else {
            return RetryOutcome::Rejected(ExpandReject::NoActiveRoot);
        };

        let Some((canonical, parent_path, depth, retryable)) =
            self.branches.get(target_path).map(|slot| {
                let retryable = match slot.status() {
                    BranchStatus::Failed(BranchFailure {
                        kind: BranchFailureKind::Listing(ListingErrorKind::DriveChanged),
                        ..
                    }) => false,
                    BranchStatus::Failed(_) | BranchStatus::Disconnected { .. } => true,
                    _ => false,
                };
                (
                    slot.native_path.clone(),
                    slot.parent_path.clone(),
                    slot.depth,
                    retryable,
                )
            })
        else {
            return RetryOutcome::NotFound;
        };

        if !retryable {
            return RetryOutcome::NotRetryable;
        }

        // Re-validate parent visibility and entry eligibility before retrying.
        let validation = if parent_path == root_native {
            Ok(lookup_and_validate_child(
                &root_folder,
                &parent_path,
                root_source,
                &canonical,
            ))
        } else if let Some(parent_branch) = self.branches.get(&parent_path) {
            match parent_branch.ready_source() {
                Some(source) => Ok(lookup_and_validate_child(
                    &parent_branch.folder,
                    &parent_path,
                    source,
                    &canonical,
                )),
                None => Err(ExpandReject::ParentNotVisible),
            }
        } else {
            Err(ExpandReject::ParentNotVisible)
        };

        let validated = match validation {
            Ok(Ok(Some(child))) => child,
            Ok(Ok(None)) => {
                let _ = self.drop_subtree(&canonical, now);
                return RetryOutcome::Rejected(ExpandReject::NotVisibleInParent);
            }
            Ok(Err(reason)) => {
                let _ = self.drop_subtree(&canonical, now);
                return RetryOutcome::Rejected(ExpandReject::Ineligible(reason));
            }
            Err(reject) => {
                let _ = self.drop_subtree(&canonical, now);
                return RetryOutcome::Rejected(reject);
            }
        };

        // Drop the old failed/disconnected slot (and any descendants, though none
        // should remain) and allocate a fresh BranchId so stale wakes from the
        // failed attempt cannot touch the retry.
        let _ = self.drop_subtree(&canonical, now);

        if self.limits.max_concurrent_loads == 0 {
            return RetryOutcome::Rejected(ExpandReject::MaxBranchesReached);
        }
        let (branch_id, queued) =
            self.admit_branch(validated, parent_path, depth, root_source, now);
        RetryOutcome::Retried { branch_id, queued }
    }

    /// Handles a targeted wake emitted by a branch worker.
    ///
    /// Stale wakes (wrong [`ScopeId`], collapsed/replaced [`BranchId`], or
    /// shut-down controller) are ignored and counted in
    /// [`TreeStats::dropped_stale_wakes`].
    pub(crate) fn poll_wake(
        &mut self,
        wake: BranchWake,
        root: Option<&RootSnapshot<'_>>,
        now: Instant,
    ) -> TreeUpdate {
        if self.shutdown {
            self.stats.dropped_stale_wakes += 1;
            return TreeUpdate::default();
        }

        let mut update = self.sync_root(root, now);

        let Some(active) = self.root.as_ref() else {
            self.stats.dropped_stale_wakes += 1;
            return update;
        };
        if wake.scope_id != active.scope_id {
            self.stats.dropped_stale_wakes += 1;
            return update;
        }
        let Some(path) = self.id_to_path.get(&wake.branch_id).cloned() else {
            self.stats.dropped_stale_wakes += 1;
            return update;
        };

        let (branch_changed, pruned_from_branch, poll_siblings) =
            self.poll_single_branch(&path, now);
        update.changed |= branch_changed;
        update.pruned_branches += pruned_from_branch;

        // If this wake completed a read or released a remote watch slot, let any
        // sibling waiting on a per-server watch slot retry immediately.
        if poll_siblings {
            let waiting_paths: Vec<PathBuf> = self
                .branches
                .values()
                .filter(|b| b.native_path != path && b.is_waiting_for_watch_slot())
                .map(|b| b.native_path.clone())
                .collect();
            for sibling in waiting_paths {
                let (c, p, _) = self.poll_single_branch(&sibling, now);
                update.changed |= c;
                update.pruned_branches += p;
            }
        }

        self.schedule_into(&mut update, root, now);
        update.next_deadline = self.next_deadline();
        update
    }

    /// Polls all active branches top-down against the root [`PaneListing`].
    pub(crate) fn poll_for_pane<RR, WW, CC>(
        &mut self,
        root_pane: Option<&PaneListing<RR, WW, CC>>,
        now: Instant,
    ) -> TreeUpdate
    where
        RR: FolderReader,
        WW: FolderWatcher,
        CC: Reachability,
    {
        let snapshot = root_pane.and_then(RootSnapshot::from_pane);
        self.poll(snapshot.as_ref(), now)
    }

    /// Synchronizes the root, polls every live branch in top-down depth order,
    /// reconciles descendants, and promotes queued branches within load limits.
    pub(crate) fn poll(&mut self, root: Option<&RootSnapshot<'_>>, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }

        let mut update = self.sync_root(root, now);
        if self.root.is_none() {
            return update;
        }

        // Poll top-down (ascending depth) so parent invalidations prune
        // descendants before polling doomed children.
        let ordered_paths = self.paths_by_depth();
        let mut any_freed_slot = false;
        for path in ordered_paths {
            if !self.branches.contains_key(&path) {
                continue;
            }
            let (changed, pruned, freed_slot) = self.poll_single_branch(&path, now);
            update.changed |= changed;
            update.pruned_branches += pruned;
            any_freed_slot |= freed_slot;
        }

        if any_freed_slot {
            let waiting_paths: Vec<PathBuf> = self
                .branches
                .values()
                .filter(|b| b.is_waiting_for_watch_slot())
                .map(|b| b.native_path.clone())
                .collect();
            for sibling in waiting_paths {
                if !self.branches.contains_key(&sibling) {
                    continue;
                }
                let (changed, pruned, _) = self.poll_single_branch(&sibling, now);
                update.changed |= changed;
                update.pruned_branches += pruned;
            }
        }

        self.schedule_into(&mut update, root, now);
        update.next_deadline = self.next_deadline();
        update
    }

    /// Advances load-stage, timeout, reconcile, and watch-retry timers across
    /// all live branches without polling active stream/watch handles.
    pub(crate) fn tick(&mut self, root: Option<&RootSnapshot<'_>>, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }

        let mut update = self.sync_root(root, now);
        if self.root.is_none() {
            return update;
        }

        let ordered_paths = self.paths_by_depth();
        for path in ordered_paths {
            if !self.branches.contains_key(&path) {
                continue;
            }
            let (changed, pruned) = self.tick_single_branch(&path, now);
            update.changed |= changed;
            update.pruned_branches += pruned;
        }

        self.schedule_into(&mut update, root, now);
        update.next_deadline = self.next_deadline();
        update
    }

    /// Explicit F5 refresh across visible branches (delegates to
    /// [`PaneListing::refresh_visible`] while respecting
    /// [`TreeLimits::max_concurrent_loads`] for failed-branch retries).
    pub(crate) fn refresh_visible(&mut self, root: &RootSnapshot<'_>, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        let mut update = self.sync_root(Some(root), now);
        if self.root.is_none() {
            return update;
        }
        self.queue_refresh(Refresh::Visible);
        self.schedule_into(&mut update, Some(root), now);
        update.next_deadline = self.next_deadline();
        update
    }

    /// Focus gain / explicit reconnect recovery for remote branches (delegates
    /// to [`PaneListing::recover_remote`]; never polls idle remote shares and
    /// respects [`TreeLimits::max_concurrent_loads`] for failed retries).
    pub(crate) fn recover_remote(&mut self, root: &RootSnapshot<'_>, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        let mut update = self.sync_root(Some(root), now);
        if self.root.is_none() {
            return update;
        }
        self.queue_refresh(Refresh::Remote);
        self.schedule_into(&mut update, Some(root), now);
        update.next_deadline = self.next_deadline();
        update
    }

    /// Applies a drive topology update *before* polling reads or watches.
    ///
    /// If the active root's drive was removed, disconnected, or replaced (even
    /// when a replacement drive arrived on the same letter), the entire Tree
    /// root scope is retired immediately: all branches are cancelled and
    /// dropped and [`ScopeId`] is bumped so no completion from the old drive
    /// incarnation can ever apply to the replacement drive.
    pub(crate) fn drives_changed(&mut self, update: &DriveUpdate, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        let replaced_root = self.root.as_ref().and_then(|active| {
            update
                .replaced(&Location::folder(active.folder.clone()))
                .then(|| (active.folder.clone(), active.generation))
        });
        if let Some(retired) = replaced_root {
            self.retired_root = Some(retired);
            return self.clear_scope(now);
        }

        // Defense in depth: retire any branch whose drive was replaced.
        let affected: Vec<PathBuf> = self
            .branches
            .values()
            .filter(|slot| update.replaced(&Location::folder(slot.folder.clone())))
            .map(|slot| slot.native_path.clone())
            .collect();
        let mut pruned = 0;
        for path in affected {
            if self.branches.contains_key(&path) {
                pruned += self.drop_subtree(&path, now);
            }
        }
        self.schedule_soon(now);
        TreeUpdate {
            changed: pruned > 0,
            pruned_branches: pruned,
            started_branches: 0,
            next_deadline: self.next_deadline(),
        }
    }

    /// Leaves Tree view (e.g. switching to Details, Grid, or Home).
    ///
    /// Immediately cancels and drops every branch and deactivates the root scope.
    pub(crate) fn leave_tree(&mut self, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        self.clear_scope(now)
    }

    /// Suspends/tears down Tree branches when the owning tab is hidden.
    ///
    /// Hidden tabs never retain active branch reads, branch watchers, or branch
    /// snapshots.
    pub(crate) fn hide_tab(&mut self, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        self.clear_scope(now)
    }

    /// Permanently shuts down the controller on window/app close.
    ///
    /// Cancels and drops all branches, clears the active root scope, and
    /// rejects all subsequent requests and wakes.
    pub(crate) fn shutdown(&mut self, now: Instant) -> TreeUpdate {
        if self.shutdown {
            return TreeUpdate::default();
        }
        let mut update = self.clear_scope(now);
        self.shutdown = true;
        update.next_deadline = None;
        update
    }

    /// Builds a [`Projection`] borrowing the root [`PaneListing`] and all
    /// ready/loading/failed branches in the active root scope.
    ///
    /// Returns `None` if the controller is inactive, shut down, or does not
    /// match `(root_pane.folder, root_pane.generation)`.
    pub(crate) fn projection_for_pane<'a, RR, WW, CC>(
        &'a self,
        root_pane: &'a PaneListing<RR, WW, CC>,
    ) -> Option<Projection<'a>>
    where
        RR: FolderReader,
        WW: FolderWatcher,
        CC: Reachability,
    {
        let root_snap = RootSnapshot::from_pane(root_pane)?;
        self.projection(&root_snap)
    }

    /// Builds a [`Projection`] borrowing `root` and all ready/loading/failed
    /// branches in the active root scope.
    ///
    /// Returns `None` if the controller is inactive, shut down, or does not
    /// match `(root.folder, root.generation)`, or if `root.source` is missing
    /// or mispaired with `root.folder`.
    pub(crate) fn projection<'a>(&'a self, root: &RootSnapshot<'a>) -> Option<Projection<'a>> {
        if self.shutdown || root.phase == RootPhase::Unavailable {
            return None;
        }
        let active = self.root.as_ref()?;
        if active.folder != *root.folder || active.generation != root.generation {
            return None;
        }
        let root_source = root.source?;
        if !source_matches_directory(root_source, &active.native_path) {
            return None;
        }

        let expanded = self
            .branches
            .values()
            .map(|slot| (slot.native_path.as_path(), slot.projection_branch()));
        Some(Projection::new(
            active.native_path.as_path(),
            root_source,
            expanded,
        ))
    }

    // --- Internal helpers ----------------------------------------------------

    fn queue_refresh(&mut self, kind: Refresh) {
        // Parents first: a failed parent takes its queued children with it.
        for path in self.paths_by_depth() {
            let slot = &self.branches[&path];
            let BranchState::Live { pane, .. } = &slot.state else {
                continue;
            };
            let wanted = match pane.phase() {
                PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => true,
                PanePhase::Failed(err) => err.kind != ListingErrorKind::DriveChanged,
                _ => false,
            };
            if wanted && !self.refresh_queue.iter().any(|(id, _)| *id == slot.id) {
                self.refresh_queue.push_back((slot.id, kind));
            }
        }
    }

    /// Starts every read of a branch: first loads in the order the folders
    /// were opened, then whatever is to be read again. Returns the first loads
    /// started and whether anything else changed.
    ///
    /// On a share all of them take turns (`max_concurrent_loads` is 1 there),
    /// and the root goes first: a lost root is waited for, and while it reads
    /// back to back one branch read goes with each of its reads.
    fn schedule(&mut self, root_source: &dyn ListingSource, now: Instant) -> (usize, bool) {
        self.due_at = None;
        self.queue_due_reads(now);
        let given_up_at = self.watch_abandoned(now);
        if self
            .root
            .as_ref()
            .is_none_or(|r| r.phase != RootPhase::Ready)
        {
            // Its next update comes back here.
            return (0, false);
        }
        self.retry_at = self.retry_at.filter(|at| now < *at);
        let started = self.start_loads(root_source, now);
        let refreshed = self.start_refreshes(now);
        // Last, since a folder that could not be read just now asks again.
        let later = self.next_due_read();
        self.due_at = later;
        if !(self.load_queue.is_empty() && self.refresh_queue.is_empty()) {
            // Anything else that holds a turn wakes us when it ends.
            self.due_at = [later, self.retry_at, given_up_at]
                .into_iter()
                .flatten()
                .min();
        }
        (started, refreshed)
    }

    fn schedule_into(
        &mut self,
        update: &mut TreeUpdate,
        root: Option<&RootSnapshot<'_>>,
        now: Instant,
    ) {
        if let Some(source) = root.and_then(|root| root.source) {
            let (started, refreshed) = self.schedule(source, now);
            update.changed |= started > 0 || refreshed;
            update.started_branches += started;
        }
    }

    /// Branches went away without a root at hand. Look at the queues next.
    fn schedule_soon(&mut self, now: Instant) {
        if !(self.load_queue.is_empty() && self.refresh_queue.is_empty()) {
            self.due_at = Some(now);
        }
    }

    /// Queue the branches that ask for a read by now, parents first, behind
    /// whatever waits already.
    fn queue_due_reads(&mut self, now: Instant) {
        for path in self.paths_by_depth() {
            let slot = &self.branches[&path];
            let BranchState::Live { pane, .. } = &slot.state else {
                continue;
            };
            if pane.read_due().is_some_and(|at| at <= now) && !self.waits_to_refresh(slot.id) {
                self.refresh_queue.push_back((slot.id, Refresh::Due));
            }
        }
    }

    /// When the next branch that is not queued yet asks for a read.
    fn next_due_read(&self) -> Option<Instant> {
        let slots = self.branches.values();
        slots
            .filter(|slot| !self.waits_to_refresh(slot.id))
            .filter_map(BranchSlot::read_due)
            .min()
    }

    fn waits_to_refresh(&self, id: BranchId) -> bool {
        self.refresh_queue.iter().any(|(queued, _)| *queued == id)
    }

    fn reads_held(&self) -> Vec<ReaderId> {
        self.root
            .as_ref()
            .filter(|root| root.share)
            .map_or_else(Vec::new, |root| self.factory.reads_held(&root.folder))
    }

    /// Cancelled reads hold their permit until the worker ends, normally at
    /// once. Returns when we stop waiting for one that does not.
    fn watch_abandoned(&mut self, now: Instant) -> Option<Instant> {
        let factory = &self.factory;
        self.abandoned
            .retain(|gone| factory.reads_held(&gone.root).contains(&gone.read));
        if let Some(root) = self.root.as_ref().map(|root| root.folder.clone()) {
            for read in self.reads_held() {
                if !self.active_read_ids().any(|active| active == read)
                    && !self.abandoned.iter().any(|gone| gone.read == read)
                {
                    self.abandoned.push(Abandoned {
                        read,
                        root: root.clone(),
                        until: now + BUSY_LIMIT,
                    });
                }
            }
        }
        let limits = self.abandoned.iter().map(|gone| gone.until);
        limits.filter(|until| now < *until).min()
    }

    fn may_read(&self, first_load: bool, now: Instant) -> bool {
        let Some(root) = &self.root else {
            return false;
        };
        let limit = self.limits.max_concurrent_loads;
        if self.retry_at.is_some() {
            false
        } else if !root.share {
            // A rescan does not hold up a folder being opened.
            let busy = if first_load {
                self.active_initial_loads()
            } else {
                self.active_reads()
            };
            busy < limit
        } else {
            let mut held = self.reads_held();
            held.retain(|id| {
                let given_up = |gone: &Abandoned| gone.read == *id && gone.until <= now;
                !self.abandoned.iter().any(given_up)
            });
            // A read that just ended may still count as active.
            held.len().max(self.active_reads()) < limit
                && (root.share_read.is_none() || self.branch_turn)
        }
    }

    fn start_refreshes(&mut self, now: Instant) -> bool {
        let mut changed = false;
        while self.may_read(false, now) {
            let Some((id, kind)) = self.refresh_queue.pop_front() else {
                break;
            };
            let Some(slot) = self
                .id_to_path
                .get(&id)
                .and_then(|path| self.branches.get_mut(path))
            else {
                continue;
            };
            let BranchState::Live { pane, .. } = &mut slot.state else {
                continue;
            };
            let shown = presentation(pane);
            match kind {
                Refresh::Visible => pane.refresh_visible(now),
                Refresh::Remote => pane.recover_remote(now),
                Refresh::Due => {}
            }
            pane.start_due_read(now);
            slot.revision += u64::from(shown != presentation(pane));
            changed = true;
            if let Some(at) = pane.read_due() {
                // Refused or quarantined. So would be the others.
                self.refresh_queue.push_front((id, Refresh::Due));
                self.retry_at = Some(at);
            } else if pane.active_read_id().is_some() {
                self.branch_turn = false;
            }
        }
        changed
    }

    fn active_reads(&self) -> usize {
        self.active_read_ids().count()
    }

    fn active_read_ids(&self) -> impl Iterator<Item = ReaderId> {
        self.branches.values().filter_map(|slot| match &slot.state {
            BranchState::Live { pane, .. } => pane.active_read_id(),
            _ => None,
        })
    }

    fn alloc_scope_id(&mut self) -> ScopeId {
        let id = ScopeId(self.next_scope_id);
        self.next_scope_id += 1;
        id
    }

    fn alloc_branch_id(&mut self) -> BranchId {
        let id = BranchId(self.next_branch_id);
        self.next_branch_id += 1;
        id
    }

    fn clear_scope(&mut self, now: Instant) -> TreeUpdate {
        let pruned = self.drop_all_branches(now);
        // The time of reads cancelled here or just before runs from now, not
        // from the next look at Tree.
        self.watch_abandoned(now);
        let had_root = self.root.take().is_some();
        if had_root || pruned > 0 {
            let _ = self.alloc_scope_id();
        }
        TreeUpdate {
            changed: had_root || pruned > 0,
            pruned_branches: pruned,
            started_branches: 0,
            next_deadline: None,
        }
    }

    fn drop_all_branches(&mut self, now: Instant) -> usize {
        let count = self.branches.len();
        let mut old = std::mem::take(&mut self.branches);
        self.id_to_path.clear();
        self.load_queue.clear();
        self.refresh_queue.clear();
        self.retry_at = None;
        self.due_at = None;
        for slot in old.values_mut() {
            slot.cancel_and_prepare_drop(now);
        }
        drop(old);
        count
    }

    fn drop_subtree(&mut self, root_branch_path: &Path, now: Instant) -> usize {
        let to_remove = self.collect_subtree_paths(root_branch_path, true);
        self.remove_paths(&to_remove, now)
    }

    fn drop_descendants(&mut self, parent_branch_path: &Path, now: Instant) -> usize {
        let to_remove = self.collect_subtree_paths(parent_branch_path, false);
        self.remove_paths(&to_remove, now)
    }

    /// Collects exact descendant paths using explicit `parent_path` ancestry
    /// (immune to string-prefix aliasing such as `a` vs `ab`).
    fn collect_subtree_paths(&self, ancestor: &Path, include_self: bool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut frontier: VecDeque<&Path> = VecDeque::new();
        if self.branches.contains_key(ancestor) {
            if include_self {
                out.push(ancestor.to_path_buf());
            }
            frontier.push_back(ancestor);
        }
        while let Some(parent) = frontier.pop_front() {
            for slot in self.branches.values() {
                if slot.parent_path.as_path() == parent {
                    out.push(slot.native_path.clone());
                    frontier.push_back(slot.native_path.as_path());
                }
            }
        }
        out
    }

    fn remove_paths(&mut self, paths: &[PathBuf], now: Instant) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let mut removed_ids = Vec::with_capacity(paths.len());
        let mut removed = 0;
        for path in paths {
            if let Some(mut slot) = self.branches.remove(path) {
                slot.cancel_and_prepare_drop(now);
                self.id_to_path.remove(&slot.id);
                removed_ids.push(slot.id);
                removed += 1;
            }
        }
        if !removed_ids.is_empty() {
            self.load_queue.retain(|id| !removed_ids.contains(id));
            self.refresh_queue
                .retain(|(id, _)| !removed_ids.contains(id));
        }
        removed
    }

    fn paths_by_depth(&self) -> Vec<PathBuf> {
        let mut items: Vec<(usize, PathBuf)> = self
            .branches
            .values()
            .map(|slot| (slot.depth, slot.native_path.clone()))
            .collect();
        items.sort_by(|(da, pa), (db, pb)| da.cmp(db).then_with(|| pa.cmp(pb)));
        items.into_iter().map(|(_, p)| p).collect()
    }

    fn propagate_view_change(
        &mut self,
        old_view: &CompactView,
        new_view: &CompactView,
        now: Instant,
    ) {
        for slot in self.branches.values_mut() {
            let BranchState::Live { pane, .. } = &mut slot.state else {
                continue;
            };
            if old_view.sort != new_view.sort {
                pane.set_sort(new_view.sort, now);
            }
            if old_view.show_hidden != new_view.show_hidden {
                pane.set_show_hidden(new_view.show_hidden, now);
            }
            if old_view.filter != new_view.filter {
                pane.set_filter(&new_view.filter, now);
            }
        }
    }

    /// Reconciles every branch top-down against its parent's current committed
    /// snapshot, dropping any branch (and its subtree) whose folder disappeared
    /// or became ineligible, or whose parent is no longer Ready.
    fn reconcile_hierarchy(&mut self, root_source: &dyn ListingSource, now: Instant) -> usize {
        let Some(active_root_path) = self.root.as_ref().map(|r| r.native_path.clone()) else {
            return 0;
        };
        let Some(active_root_folder) = self.root.as_ref().map(|r| r.folder.clone()) else {
            return 0;
        };

        let mut total_pruned = 0;
        let ordered_paths = self.paths_by_depth();
        for path in ordered_paths {
            let Some((parent_path, is_ready)) = self
                .branches
                .get(&path)
                .map(|slot| (slot.parent_path.clone(), slot.ready_source().is_some()))
            else {
                continue;
            };

            let keep = if parent_path == active_root_path {
                matches!(
                    lookup_and_validate_child(
                        &active_root_folder,
                        &active_root_path,
                        root_source,
                        &path,
                    ),
                    Ok(Some(_))
                )
            } else if let Some(parent_slot) = self.branches.get(&parent_path) {
                parent_slot.ready_source().is_some_and(|parent_source| {
                    matches!(
                        lookup_and_validate_child(
                            &parent_slot.folder,
                            &parent_slot.native_path,
                            parent_source,
                            &path,
                        ),
                        Ok(Some(_))
                    )
                })
            } else {
                false
            };

            if !keep {
                total_pruned += self.drop_subtree(&path, now);
            } else if !is_ready {
                total_pruned += self.drop_descendants(&path, now);
            }
        }

        total_pruned
    }

    fn poll_single_branch(&mut self, path: &Path, now: Instant) -> (bool, usize, bool) {
        let mut changed = false;
        let mut pruned = 0;
        let mut drop_children = false;
        let mut reconcile_children = false;
        let mut freed_load_or_watch = false;

        if let Some(slot) = self.branches.get_mut(path) {
            let native_path = slot.native_path.clone();
            let mut transition_to_mismatch = false;
            if let BranchState::Live {
                pane,
                ready_generation,
            } = &mut slot.state
            {
                let was_loading = pane.phase().is_loading();
                let was_ready = matches!(pane.phase(), PanePhase::Ready { .. });
                let prev_watch = pane.watch_status().clone();

                let shown = presentation(pane);
                let upd = pane.poll(now);
                changed |= upd.changed;
                if !upd.remaps.is_empty() || shown != presentation(pane) {
                    slot.revision += 1;
                }

                let is_ready = matches!(pane.phase(), PanePhase::Ready { .. });
                let is_loading = pane.phase().is_loading();
                let cur_gen = pane.generation();

                if was_loading && !is_loading {
                    freed_load_or_watch = true;
                }
                if matches!(prev_watch, WatchStatus::Pending { .. })
                    && !matches!(pane.watch_status(), WatchStatus::Pending { .. })
                {
                    freed_load_or_watch = true;
                }

                if is_ready {
                    let bound_ok = pane
                        .listing()
                        .is_some_and(|snap| source_matches_directory(snap, &native_path));
                    if !bound_ok {
                        // Reject mispaired directory snapshot: cancel and drop the
                        // entire PaneListing (including any active/pending watch)
                        // so it can never enter Projection or keep watching.
                        let _ = pane.suspend_reads(now);
                        transition_to_mismatch = true;
                        self.stats.binding_mismatches += 1;
                        changed = true;
                        drop_children = true;
                        freed_load_or_watch = true;
                    } else {
                        if let Some(prev_gen) = *ready_generation
                            && prev_gen != cur_gen
                        {
                            // Directory incarnation changed (e.g. local Signal::Lost
                            // followed by a fresh scan): never keep old descendants.
                            drop_children = true;
                        }
                        *ready_generation = Some(cur_gen);
                        if !was_ready || upd.changed || !upd.remaps.is_empty() {
                            reconcile_children = true;
                        }
                    }
                } else {
                    if was_ready || ready_generation.is_some() {
                        drop_children = true;
                    }
                    if matches!(
                        pane.phase(),
                        PanePhase::Failed(_) | PanePhase::Disconnected { .. }
                    ) {
                        drop_children = true;
                    }
                }
            }
            if transition_to_mismatch {
                slot.state = BranchState::BindingMismatch;
                slot.revision += 1;
            }
        }

        if drop_children {
            pruned += self.drop_descendants(path, now);
            if pruned > 0 {
                changed = true;
            }
        } else if reconcile_children {
            pruned += self.reconcile_children_of(path, now);
            if pruned > 0 {
                changed = true;
            }
        }

        (changed, pruned, freed_load_or_watch)
    }

    fn tick_single_branch(&mut self, path: &Path, now: Instant) -> (bool, usize) {
        let mut changed = false;
        let mut drop_children = false;

        if let Some(slot) = self.branches.get_mut(path)
            && let BranchState::Live { pane, .. } = &mut slot.state
        {
            let was_ready = matches!(pane.phase(), PanePhase::Ready { .. });
            let shown = presentation(pane);
            let upd = pane.tick(now);
            changed |= upd.changed;
            slot.revision += u64::from(shown != presentation(pane));
            let is_ready = matches!(pane.phase(), PanePhase::Ready { .. });
            if was_ready && !is_ready {
                drop_children = true;
            }
        }

        let mut pruned = 0;
        if drop_children {
            pruned += self.drop_descendants(path, now);
            if pruned > 0 {
                changed = true;
            }
        }
        (changed, pruned)
    }

    fn reconcile_children_of(&mut self, parent_path: &Path, now: Instant) -> usize {
        let direct_children: Vec<PathBuf> = self
            .branches
            .values()
            .filter(|slot| slot.parent_path.as_path() == parent_path)
            .map(|slot| slot.native_path.clone())
            .collect();
        if direct_children.is_empty() {
            return 0;
        }

        let Some(parent_slot) = self.branches.get(parent_path) else {
            return 0;
        };
        let parent_folder = parent_slot.folder.clone();
        let parent_native = parent_slot.native_path.clone();

        let to_drop: Vec<PathBuf> = match parent_slot.ready_source() {
            None => direct_children,
            Some(parent_source) => direct_children
                .into_iter()
                .filter(|child_path| {
                    !matches!(
                        lookup_and_validate_child(
                            &parent_folder,
                            &parent_native,
                            parent_source,
                            child_path,
                        ),
                        Ok(Some(_))
                    )
                })
                .collect(),
        };

        let mut pruned = 0;
        for child_path in to_drop {
            if self.branches.contains_key(&child_path) {
                pruned += self.drop_subtree(&child_path, now);
            }
        }
        pruned
    }

    /// Re-validates each queued branch against its parent's current rows
    /// before its first read.
    fn start_loads(&mut self, root_source: &dyn ListingSource, now: Instant) -> usize {
        let Some((scope_id, root_folder, root_native, view)) = self.root.as_ref().map(|r| {
            (
                r.scope_id,
                r.folder.clone(),
                r.native_path.clone(),
                r.view.clone(),
            )
        }) else {
            return 0;
        };

        let mut started = 0;
        while self.may_read(true, now) {
            let Some(branch_id) = self.load_queue.pop_front() else {
                break;
            };
            let Some(path) = self.id_to_path.get(&branch_id).cloned() else {
                continue;
            };
            let Some((parent_path, folder, is_queued)) = self.branches.get(&path).map(|slot| {
                (
                    slot.parent_path.clone(),
                    slot.folder.clone(),
                    matches!(slot.state, BranchState::Queued),
                )
            }) else {
                continue;
            };
            if !is_queued {
                continue;
            }

            // Re-verify parent visibility and entry eligibility before starting I/O.
            let still_valid = if parent_path == root_native {
                matches!(
                    lookup_and_validate_child(&root_folder, &root_native, root_source, &path),
                    Ok(Some(_))
                )
            } else if let Some(parent_slot) = self.branches.get(&parent_path) {
                parent_slot.ready_source().is_some_and(|parent_source| {
                    matches!(
                        lookup_and_validate_child(
                            &parent_slot.folder,
                            &parent_slot.native_path,
                            parent_source,
                            &path,
                        ),
                        Ok(Some(_))
                    )
                })
            } else {
                false
            };

            if !still_valid {
                let _ = self.drop_subtree(&path, now);
                continue;
            }

            let pane = self.start_branch_pane(scope_id, branch_id, &folder, &view, now);
            let busy = refused_as_busy(&pane);
            if pane.active_read_id().is_some() {
                self.branch_turn = false;
            }
            if let Some(slot) = self.branches.get_mut(&path) {
                if busy {
                    let since = *slot.busy_since.get_or_insert(now);
                    if now.saturating_duration_since(since) < BUSY_LIMIT {
                        // Keep its place. The lane may be full of other panes' work.
                        self.load_queue.push_front(branch_id);
                        self.retry_at = Some(now + BUSY_RETRY);
                        break;
                    }
                }
                slot.state = BranchState::Live {
                    pane,
                    ready_generation: None,
                };
                slot.revision += 1;
                started += 1;
            }
        }

        started
    }

    /// Queue a branch for its first read, which starts now if it is its turn.
    fn admit_branch(
        &mut self,
        child: ValidatedChild,
        parent_path: PathBuf,
        depth: usize,
        root_source: &dyn ListingSource,
        now: Instant,
    ) -> (BranchId, bool) {
        let id = self.alloc_branch_id();
        let path = child.native_path;
        self.id_to_path.insert(id, path.clone());
        self.branches.insert(
            path.clone(),
            BranchSlot {
                id,
                folder: child.folder,
                native_path: path.clone(),
                parent_path,
                depth,
                state: BranchState::Queued,
                revision: 0,
                busy_since: None,
            },
        );
        self.load_queue.push_back(id);
        self.schedule(root_source, now);
        let queued = self
            .branches
            .get(&path)
            .is_some_and(|slot| matches!(slot.state, BranchState::Queued));
        (id, queued)
    }

    fn start_branch_pane(
        &mut self,
        scope_id: ScopeId,
        branch_id: BranchId,
        folder: &FolderPath,
        view: &CompactView,
        now: Instant,
    ) -> Box<PaneListing<F::Reader, F::Watcher, F::Reachability>> {
        let mut pane = self.factory.create_branch(BranchWake {
            scope_id,
            branch_id,
        });
        pane.set_managed();
        if pane.sort() != view.sort {
            pane.set_sort(view.sort, now);
        }
        if pane.show_hidden() != view.show_hidden {
            pane.set_show_hidden(view.show_hidden, now);
        }
        if pane.filter() != view.filter {
            pane.set_filter(&view.filter, now);
        }
        let _ = pane.navigate(Location::folder(folder.clone()), now);
        Box::new(pane)
    }
}

impl<F: BranchFactory> Drop for TreeRuntime<F> {
    fn drop(&mut self) {
        if !self.branches.is_empty() {
            let now = Instant::now();
            let _ = self.drop_all_branches(now);
        }
    }
}
