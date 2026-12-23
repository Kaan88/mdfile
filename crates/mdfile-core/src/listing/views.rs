//! A scan owns its view until completion. Coalesce later requests and prepare
//! only the latest one, without restarting remote I/O or re-filtering batches.
use super::*;

const RECONCILE_AFTER: Duration = Duration::from_secs(30);

/// Between attempts of a managed listing that its server refused.
const QUEUED_RETRY: Duration = Duration::from_millis(200);
/// While the server is quarantined. No I/O, only the cache is asked.
pub(super) const QUARANTINE_CHECK: Duration = Duration::from_secs(1);
/// Refusals in a row (about 15 s) before the listing says that it is stale.
/// It keeps trying.
const REFUSALS_SHOWN: u8 = 75;

impl<R: FolderReader, W: FolderWatcher, C: Reachability> PaneListing<R, W, C> {
    /// Time of the last successful scan, unaffected by sorting, watch loss or retries.
    pub fn scanned_at(&self) -> Option<Instant> {
        self.scanned_at
    }

    /// The read behind the displayed committed rows. Sorting and filtering keep
    /// it; every refresh replaces it, even one that found nothing different.
    pub fn scan(&self) -> Option<Scan> {
        self.listing()?;
        self.scan
    }

    /// What the live watch reported in this generation since the last call.
    pub fn take_touched(&mut self) -> Touched {
        std::mem::take(&mut self.touched)
    }

    /// Requested settings, which may still be in flight.
    pub fn sort(&self) -> Sort {
        self.target_view.sort
    }
    pub fn filter(&self) -> &str {
        &self.target_view.filter
    }
    pub fn show_hidden(&self) -> bool {
        self.target_view.show_hidden
    }

    /// Settings of the displayed rows, including previous content during Quiet.
    pub fn displayed_view(&self) -> Option<&CompactView> {
        self.content_location()?;
        match &self.phase {
            PanePhase::Streaming { .. } => Some(&self.active_read.as_ref()?.view),
            PanePhase::Loading { .. }
                if let Some(PreviousContent::Incomplete { view, .. }) = &self.previous =>
            {
                Some(view)
            }
            _ => Some(&self.committed_view),
        }
    }

    pub fn view_pending(&self) -> bool {
        self.view_job.is_some()
            || self.view_retry.is_some()
            // A background read can be the one that brings the new settings in.
            || self.active_read.as_ref().is_some_and(|r| {
                r.view != self.target_view || (r.background && r.view != self.committed_view)
            })
    }

    /// A failed view keeps the committed rows. Reissue the setting to retry.
    pub fn view_error(&self) -> Option<&io::Error> {
        self.view_error.as_ref()
    }

    /// The last automatic refresh exhausted its retry budget. Rows and
    /// native notifications are still usable; a fresh invalidation can retry.
    pub fn refresh_error(&self) -> Option<&ListingError> {
        self.refresh_error.as_ref()
    }

    /// Hand scheduling to an owner of many listings. On a share this listing
    /// then never starts a background scan itself: catch-up after a watch
    /// starts, reconnect, live changes and F5 only set [`Self::read_due`], and
    /// a refusal by a busy server does not use up the reconnect. A first scan
    /// refused during quarantine fails and stays due. A local
    /// listing whose watch could not be registered is scanned every 30 s.
    pub fn set_managed(&mut self) {
        self.managed = true;
    }

    pub fn is_remote(&self) -> bool {
        self.target_location()
            .is_some_and(|location| self.reachability.is_remote(location))
    }

    /// When the owner should next call [`Self::start_due_read`], if at all.
    pub fn read_due(&self) -> Option<Instant> {
        self.read_due.filter(|_| self.active_read.is_none())
    }

    /// Start the scan that is due. It stays due after a refusal by a busy
    /// server and during quarantine, with a later time.
    pub fn start_due_read(&mut self, now: Instant) {
        if self.read_due().is_none_or(|at| now < at) {
            return;
        }
        match &self.phase {
            PanePhase::Ready { .. } => {
                self.read_due = None;
                self.start_background_read(now);
            }
            PanePhase::Disconnected { location, .. } => {
                if self.reachability.check(location, now).is_some() {
                    self.read_due = Some(now + QUARANTINE_CHECK);
                } else {
                    self.read_due = None;
                    self.start_background_read(now);
                }
            }
            PanePhase::Failed(error) => {
                if self.reachability.check(&error.location, now).is_some() {
                    self.read_due = Some(now + QUARANTINE_CHECK);
                    return;
                }
                let shown = error.clone();
                self.navigate(shown.location.clone(), now);
                if matches!(&self.phase, PanePhase::Failed(e) if e.kind == ListingErrorKind::Busy) {
                    self.phase = PanePhase::Failed(shown);
                    self.read_due = Some(now + QUEUED_RETRY);
                }
            }
            _ => self.read_due = None,
        }
    }

    /// Shared by focus gain, remote watch activation (including reconnect)
    /// and explicit reconnect notifications. No polling of idle shares.
    pub fn recover_remote(&mut self, now: Instant) {
        if !self.drive_changed()
            && self
                .target_location()
                .is_some_and(|loc| self.reachability.is_remote(loc))
        {
            self.refresh_visible(now);
        }
    }

    /// F5: keep usable rows during an admitted refresh. A disconnected pane
    /// remains disconnected until a new scan actually succeeds.
    pub fn refresh_visible(&mut self, now: Instant) {
        match &self.phase {
            PanePhase::Ready { .. } | PanePhase::Disconnected { .. } => self.invalidate(now),
            PanePhase::Failed(_) if self.managed && self.is_remote() => {
                self.read_due.get_or_insert(now);
            }
            PanePhase::Failed(error) if self.reachability.check(&error.location, now).is_none() => {
                self.navigate(error.location.clone(), now);
            }
            _ => {}
        }
    }

    pub fn set_sort(&mut self, sort: Sort, now: Instant) {
        self.target_view.sort = sort;
        self.request_view(now);
    }

    pub fn toggle_sort(&mut self, column: Column, now: Instant) {
        let descending = self.sort().column == column && !self.sort().descending;
        self.set_sort(Sort { column, descending }, now);
    }

    pub fn set_filter(&mut self, filter: &str, now: Instant) {
        self.target_view.filter = filter.to_owned();
        self.request_view(now);
    }

    pub fn set_show_hidden(&mut self, show: bool, now: Instant) {
        self.target_view.show_hidden = show;
        self.request_view(now);
    }

    pub(super) fn cancel_view(&mut self) {
        // Dropping a job removes queued work and suppresses publication.
        self.view_job = None;
        self.view_retry = None;
        self.view_attempts = 0;
        self.view_error = None;
    }

    pub(super) fn request_view(&mut self, now: Instant) {
        self.cancel_view();
        if self.active_read.is_none() && self.target_view != self.committed_view {
            self.submit(now);
        }
    }

    fn submit(&mut self, now: Instant) {
        self.view_retry = None;
        let Some(rows) = self.listing.as_ref() else {
            return;
        };
        self.view_attempts += 1;
        match self.reader.prepare(rows, self.target_view.clone()) {
            Ok(job) => self.view_job = Some(job),
            Err(error) => self.view_failed(error, now),
        }
    }

    fn view_failed(&mut self, error: io::Error, now: Instant) {
        // Both queue pressure and disposal credit can be temporary. Never
        // spin on a snapshot too large for the process budget.
        if error.kind() == io::ErrorKind::WouldBlock && self.view_attempts < 4 {
            self.view_retry = Some(now + Duration::from_millis(10 << self.view_attempts));
        } else {
            self.target_view = self.committed_view.clone();
            self.view_error = Some(error);
        }
    }

    pub(super) fn poll_view(&mut self, now: Instant, remaps: &mut Vec<Remap>) -> bool {
        let Some(result) = self.view_job.as_ref().and_then(ViewJob::finished) else {
            return false;
        };
        self.view_job = None;
        match result {
            Ok(rows) => {
                self.committed_view = self.target_view.clone();
                self.install(Snapshot::Prepared(rows), remaps);
            }
            Err(error) => self.view_failed(error, now),
        }
        true
    }

    fn install(&mut self, next: Snapshot, remaps: &mut Vec<Remap>) {
        if let Some(old) = self.listing.take() {
            self.invalidated_or_replaced = true;
            remaps.push(Remap::committed(old, &next));
        }
        self.listing = Some(next);
    }

    pub(super) fn schedule_reconcile(&mut self, now: Instant) {
        self.reconcile_at = self
            .target_location()
            .filter(|loc| !self.reachability.is_remote(loc))
            .map(|_| now + RECONCILE_AFTER);
    }

    pub(super) fn advance_jobs(&mut self, now: Instant) -> bool {
        if self.reconnect_at.is_some_and(|at| now >= at) {
            self.reconnect_at = None;
            self.reconnect_used = true;
            self.recover_remote(now);
            return true;
        }
        if self.view_retry.is_some_and(|at| now >= at) {
            self.submit(now);
            return true;
        }
        if self.reconcile_at.is_some_and(|at| now >= at) {
            self.reconcile_at = None;
            if let PanePhase::Ready { location } = &self.phase
                && !self.reachability.is_remote(location)
            {
                let location = location.clone();
                // A silent native backend cannot report its own loss. Renew
                // independently of scan completions and keep the old handle
                // during bounded registration retries.
                if self.watch_status == WatchStatus::Active {
                    self.begin_watch_registration(&location, now, 1);
                } else if self.managed
                    && let WatchStatus::Failed {
                        next_retry_at: None,
                        ..
                    } = self.watch_status
                {
                    // One attempt per scan: other watches may have closed.
                    self.begin_watch_registration(&location, now, MAX_WATCH_START_ATTEMPTS);
                }
                self.schedule_reconcile(now);
                self.invalidate(now);
            }
            return true;
        }
        if self.refresh_retry.is_some_and(|at| now >= at) {
            self.refresh_retry = None;
            self.invalidate(now);
            return true;
        }
        if let Some(read) = &self.active_read
            && read.background
            && now >= read.admitted_at + TIMEOUT_AFTER
        {
            let location = read.target.clone();
            let server_key = read.server_key.clone();
            self.cancel_active_read();
            self.read_failed(
                location,
                server_key.as_deref(),
                io::ErrorKind::TimedOut.into(),
                true,
                now,
            );
            return true;
        }
        false
    }

    pub(super) fn invalidate(&mut self, now: Instant) {
        self.invalidated_or_replaced = true;
        if self.refresh_retry.is_some() {
            // The scheduled full read covers every invalidation before it starts.
            return;
        }
        if self.active_read.is_some() {
            self.dirty = true;
            return;
        }
        if self.managed && self.is_remote() {
            self.reconnect_at = None;
            self.read_due.get_or_insert(now);
            return;
        }
        self.start_background_read(now);
    }

    fn start_background_read(&mut self, now: Instant) {
        let (PanePhase::Ready { location } | PanePhase::Disconnected { location, .. }) =
            &self.phase
        else {
            return;
        };
        let location = location.clone();
        if self.reachability.check(&location, now).is_some() {
            if matches!(self.phase, PanePhase::Ready { .. }) {
                self.disconnect_remote(location, now);
            }
            return;
        }
        let Some(path) = location.as_folder() else {
            return;
        };
        self.reconnect_at = None;
        let admission_token = self.reachability.admission_token(&location);
        let server_key = self.reachability.remote_key(&location);
        let view = self.target_view.clone();
        let admitted_wall = SystemTime::now();
        match self
            .reader
            .start_read(path, self.batch_options, view.clone())
        {
            Ok(handle) => {
                self.cancel_view();
                self.active_read = Some(ActiveRead {
                    id: handle.id(),
                    handle,
                    target: location,
                    generation: self.generation,
                    admitted_at: now,
                    admitted_wall,
                    admission_token,
                    server_key,
                    view,
                    background: true,
                    stream: StreamBuffer::default(),
                    batches_received: 0,
                });
            }
            Err(error) => self.read_failed(location, server_key.as_deref(), error, true, now),
        }
    }

    fn read_failed(
        &mut self,
        location: Location,
        server_key: Option<&str>,
        error: io::Error,
        background: bool,
        now: Instant,
    ) {
        let remote = server_key.is_some();
        if background && effective_io_kind(&error) == io::ErrorKind::WouldBlock {
            // Both a saturated server permit and exhausted compact disposal
            // credit can clear without touching the current rows or watch.
            self.dirty = false;
            self.refresh_failures = self.refresh_failures.saturating_add(1);
            if self.managed && remote {
                self.read_due = Some(now + QUEUED_RETRY);
                if self.refresh_failures >= REFUSALS_SHOWN {
                    self.refresh_error = Some(ListingError::from_io(location, &error, remote));
                }
            } else if self.refresh_failures < 4 {
                self.refresh_retry = Some(now + Duration::from_millis(50 << self.refresh_failures));
            } else {
                self.refresh_failures = 0;
                self.refresh_error = Some(ListingError::from_io(location, &error, remote));
            }
            if !self.view_pending() && self.target_view != self.committed_view {
                self.request_view(now);
            }
            return;
        }
        if is_timeout_or_unreachable_io(&error) {
            self.reachability.timeout_for(&location, server_key, now);
            if background && remote {
                self.disconnect_remote(location, now);
                return;
            }
        }
        self.clear_watch();
        self.previous = None;
        self.listing = None;
        self.cancel_view();
        self.phase = PanePhase::Failed(ListingError::from_io(location, &error, remote));
    }

    pub(super) fn poll_read(
        &mut self,
        now: Instant,
    ) -> (bool, Vec<Remap>, Option<ProvisionalRemap>) {
        let read = self.active_read.as_mut().expect("active scan");
        let mut changed = false;
        let mut remaps = Vec::new();
        let mut provisional = None;
        for event in read.handle.take_events() {
            if event.id() != read.id || read.generation != self.generation {
                self.dropped_stale_events += 1;
                continue;
            }
            match event {
                ReaderEvent::Error { error, .. } => {
                    self.had_item_error = true;
                    if read.server_key.is_some() && is_timeout_or_unreachable_io(&error) {
                        // A directory iterator may report a broken connection
                        // as an item error, then end with a successful prefix.
                        // Stop immediately, even if Complete is already queued.
                        let target = read.target.clone();
                        let background = read.background;
                        let server_key = read.server_key.clone();
                        self.cancel_active_read();
                        self.read_failed(target, server_key.as_deref(), error, background, now);
                        changed = true;
                        break;
                    }
                    continue;
                }
                ReaderEvent::Complete { result, .. } => {
                    let read = self.active_read.take().expect("completing scan");
                    let target = read.target;
                    match result {
                        Err(error) => self.read_failed(
                            target,
                            read.server_key.as_deref(),
                            error,
                            read.background,
                            now,
                        ),
                        Ok(next) => {
                            self.scanned_at = Some(now);
                            self.scan = Some(Scan {
                                serial: self.scan.map_or(1, |scan| scan.serial + 1),
                                started: read.admitted_at,
                                wall: read.admitted_wall,
                            });
                            self.refresh_failures = 0;
                            self.refresh_error = None;
                            self.reachability.reachable_for(
                                &target,
                                read.server_key.as_deref(),
                                read.admitted_at,
                                read.admission_token,
                                now,
                            );
                            if matches!(self.phase, PanePhase::Streaming { .. }) {
                                provisional = Some(Remap::provisional(read.stream, &next));
                            }
                            self.previous = None;
                            self.committed_view = read.view;
                            self.install(next, &mut remaps);
                            if read.background
                                && let Some(watch) = &mut self.active_watch
                            {
                                watch.caught_up_at.get_or_insert(now);
                            }
                            if !read.background
                                || matches!(self.phase, PanePhase::Disconnected { .. })
                            {
                                self.phase = PanePhase::Ready {
                                    location: target.clone(),
                                };
                                self.begin_watch_registration(&target, now, 1);
                            }
                            if std::mem::take(&mut self.dirty) {
                                self.invalidate(now);
                            } else if !self.view_pending() {
                                self.request_view(now);
                            }
                        }
                    }
                    changed = true;
                    break;
                }
                ReaderEvent::Batch { entries, .. } => {
                    if !read.background {
                        read.stream.parts.push(entries);
                    }
                }
                #[cfg(test)]
                ReaderEvent::FixtureBatch { mut entries, .. } => {
                    entries.retain(|e| {
                        (read.view.show_hidden || !e.hidden)
                            && e.name
                                .to_lowercase()
                                .contains(&read.view.filter.to_lowercase())
                    });
                    read.stream.fixture.extend(entries);
                }
            }
            // Only a completed enumeration establishes reachability.
            read.batches_received += 1;
            if !read.background && read.stream.len() != 0 {
                self.phase = PanePhase::Streaming {
                    target: read.target.clone(),
                    started_at: read.admitted_at,
                    batches_received: read.batches_received,
                    entries_streamed: read.stream.parts.total(),
                };
                changed = true;
            }
        }
        (changed, remaps, provisional)
    }
}
