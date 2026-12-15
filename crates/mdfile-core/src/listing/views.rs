//! A scan owns its view until completion. Coalesce later requests and prepare
//! only the latest one, without restarting remote I/O or re-filtering batches.
use super::*;

const RECONCILE_AFTER: Duration = Duration::from_secs(30);

impl<R: FolderReader, W: FolderWatcher, C: Reachability> PaneListing<R, W, C> {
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
            || self
                .active_read
                .as_ref()
                .is_some_and(|r| r.view != self.target_view)
    }

    /// A failed view keeps the committed rows. Reissue the setting to retry.
    pub fn view_error(&self) -> Option<&io::Error> {
        self.view_error.as_ref()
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
        if self.view_retry.is_some_and(|at| now >= at) {
            self.submit(now);
            return true;
        }
        if self.reconcile_at.is_some_and(|at| now >= at) {
            self.invalidate(now);
            return true;
        }
        if let Some(read) = &self.active_read
            && read.background
            && now >= read.admitted_at + TIMEOUT_AFTER
        {
            let location = read.target.clone();
            self.cancel_active_read();
            self.read_failed(location, io::ErrorKind::TimedOut.into(), true, now);
            return true;
        }
        false
    }

    pub(super) fn invalidate(&mut self, now: Instant) {
        self.reconcile_at = None;
        if self.active_read.is_some() {
            self.dirty = true;
            return;
        }
        let PanePhase::Ready { location } = &self.phase else {
            return;
        };
        let location = location.clone();
        if self.reachability.check(&location, now).is_some() {
            self.disconnect_remote(location, now);
            return;
        }
        let Some(path) = location.as_folder() else {
            return;
        };
        let admission_token = self.reachability.admission_token(&location);
        let view = self.target_view.clone();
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
                    admission_token,
                    view,
                    background: true,
                    stream: StreamBuffer::default(),
                    batches_received: 0,
                    entry_errors: 0,
                });
            }
            Err(error) => self.read_failed(location, error, true, now),
        }
    }

    fn read_failed(
        &mut self,
        location: Location,
        error: io::Error,
        background: bool,
        now: Instant,
    ) {
        let remote = self.reachability.is_remote(&location);
        if is_timeout_or_unreachable_io(&error) {
            self.reachability.record_timeout(&location, now);
            if background && remote {
                self.disconnect_remote(location, now);
                self.request_view(now);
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
                ReaderEvent::Error { .. } => {
                    read.entry_errors += 1;
                    continue;
                }
                ReaderEvent::Complete { result, .. } => {
                    let read = self.active_read.take().expect("completing scan");
                    let target = read.target;
                    match result {
                        Err(error) => self.read_failed(target, error, read.background, now),
                        Ok(next) => {
                            self.reachability.record_reachable_since(
                                &target,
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
                            if !read.background {
                                self.phase = PanePhase::Ready {
                                    location: target.clone(),
                                };
                                self.begin_watch_registration(&target, now, 1);
                            } else {
                                self.schedule_reconcile(now);
                            }
                            if std::mem::take(&mut self.dirty) {
                                self.invalidate(now);
                            } else {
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
            self.reachability.record_reachable_since(
                &read.target,
                read.admitted_at,
                read.admission_token,
                now,
            );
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
