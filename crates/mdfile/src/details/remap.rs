//! One lazy worker and one result slot per pane. While a view is being
//! reconciled the app defers installing another view (see `poll_listing`).
use mdfile_core::listing::Remap;
use mdshared_ui::select::Selection;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender},
};

const INLINE: usize = 256;

struct Job {
    generation: u64,
    value: Selection,
    maps: Vec<Remap>,
    done: SyncSender<(Selection, usize)>,
}

#[derive(Default)]
pub(super) struct Selected {
    count: std::cell::Cell<Option<usize>>,
    #[cfg(test)]
    pub scans: std::cell::Cell<usize>,
    pub value: Selection,
    generation: Arc<AtomicU64>,
    worker: Option<Worker>,
    pending: Option<Receiver<(Selection, usize)>>,
    pub error: Option<&'static str>,
}

impl Drop for Selected {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Release);
    }
}

struct Worker {
    wake: SyncSender<()>,
    latest: Arc<Mutex<Option<Job>>>,
}

fn run(jobs: Receiver<()>, latest: Arc<Mutex<Option<Job>>>, current: Arc<AtomicU64>) {
    for () in jobs {
        let Some(mut job) = latest.lock().unwrap().take() else {
            continue;
        };
        let cancelled = || current.load(Ordering::Acquire) != job.generation;
        if cancelled() {
            continue;
        }
        // The expensive part is exact-name lookup. Stop enumerating as soon
        // as a replacing click or navigation makes this result obsolete.
        let lookup = |i| job.maps.iter().try_fold(i, |row, map| map.get(row));
        let mut mapped = Vec::new();
        for i in job.value.iter() {
            if cancelled() {
                break;
            }
            mapped.push((i, lookup(i)));
        }
        if cancelled() {
            continue;
        }
        // Selection::remap requests each selected index in order, then the
        // independent cursor and anchor. Reuse lookups, not paths or names.
        let index = std::cell::Cell::new(0);
        job.value.remap(|row| {
            let n = index.get();
            index.set(n + 1);
            match mapped.get(n) {
                Some(&(i, result)) if i == row => result,
                _ => lookup(row),
            }
        });
        if !cancelled() {
            let count = job.value.len();
            let _ = job.done.try_send((job.value, count));
        }
    }
}

impl Selected {
    pub fn count(&self) -> usize {
        if let Some(n) = self.count.get() {
            return n;
        }
        #[cfg(test)]
        self.scans.set(self.scans.get() + 1);
        let n = self.value.len();
        self.count.set(Some(n));
        n
    }
    pub fn edit(&mut self) -> &mut Selection {
        self.count.set(None);
        self.generation.fetch_add(1, Ordering::Release);
        self.pending = None;
        self.error = None;
        &mut self.value
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// False means the remap failed; dependent input has no valid base.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else { return true };
        match rx.try_recv() {
            Ok((value, count)) => {
                self.count.set(Some(count));
                self.value = value;
            }
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(_) => {
                self.worker = None;
                self.error = Some("Selection worker stopped · Select items again");
                self.pending = None;
                return false;
            }
        }
        self.pending = None;
        true
    }

    pub fn remap(&mut self, maps: Vec<Remap>) {
        self.count.set(None);
        debug_assert!(!self.pending());
        // len() visits every run. This check stays bounded even after a
        // sort has scattered a large selection into individual rows.
        if self.value.iter().nth(INLINE).is_none() {
            for map in maps {
                self.value.remap(map.mapping());
            }
            return;
        }
        if self.worker.is_none() {
            let (tx, rx) = mpsc::sync_channel(1);
            let generation = self.generation.clone();
            let latest = Arc::new(Mutex::new(None));
            let slot = latest.clone();
            if std::thread::Builder::new()
                .name("details-remap".into())
                .spawn(move || run(rx, slot, generation))
                .is_err()
            {
                self.error = Some("Cannot start selection worker · Select items again");
                self.value.reset();
                return;
            }
            self.worker = Some(Worker { wake: tx, latest });
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (done, rx) = mpsc::sync_channel(1);
        let job = Job {
            generation,
            value: std::mem::take(&mut self.value),
            maps,
            done,
        };
        let worker = self.worker.as_ref().unwrap();
        *worker.latest.lock().unwrap() = Some(job);
        match worker.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => self.pending = Some(rx),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.worker = None;
                self.error = Some("Selection worker stopped · Select items again");
            }
        }
    }
}
