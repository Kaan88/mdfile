//! One FIFO for both workers: a blocked read owns only its own thread.
//! The controller reserves every job through drain, including its pixels.

use super::{Arc, AtomicBool, Done, Epoch, Job, Key, Ordering, Source, VecDeque};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Condvar, Mutex},
    thread,
};

/// With the number of the scan it was admitted under.
type Result = (Arc<Key>, u64, Done);

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    active: Vec<(Arc<Key>, Arc<AtomicBool>)>,
    done: Vec<Result>,
    closed: bool,
}

impl State {
    fn cancel(&mut self, matches: impl Fn(&Arc<Key>) -> bool) {
        self.queue.retain(|job| !matches(&job.key));
        self.done.retain(|(key, ..)| !matches(key));
        for (key, stop) in &self.active {
            if matches(key) {
                stop.store(true, Ordering::Relaxed);
            }
        }
    }
}

struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    source: Arc<dyn Source>,
    wake: Box<dyn Fn() + Send + Sync>,
}

pub(super) struct Workers {
    shared: Arc<Shared>,
    started: usize,
    #[cfg(test)]
    pub(super) fail_spawn: bool,
}

impl Workers {
    pub(super) fn new(source: Arc<dyn Source>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::default(),
                ready: Condvar::new(),
                source,
                wake: Box::new(wake),
            }),
            started: 0,
            #[cfg(test)]
            fail_spawn: false,
        }
    }

    fn spawn(&self) -> bool {
        #[cfg(test)]
        if self.fail_spawn {
            return false;
        }
        let shared = self.shared.clone();
        thread::Builder::new()
            .name("mdfile-thumbnail".into())
            .spawn(move || shared.run())
            .is_ok()
    }

    pub(super) fn submit(&mut self, job: Job) -> bool {
        let mut state = self.shared.state.lock().unwrap();
        // Count queued demand even before an idle worker has woken to claim
        // the first job. Cancelled reads still occupy their physical thread.
        if self.started < 2 && state.active.len() + state.queue.len() >= self.started {
            if self.spawn() {
                self.started += 1;
            } else if self.started == 0 {
                return false;
            }
        }
        state.queue.push_back(job);
        self.shared.ready.notify_one();
        true
    }

    pub(super) fn cancel(&self, matches: impl Fn(&Arc<Key>) -> bool) {
        self.shared.state.lock().unwrap().cancel(matches);
    }

    /// A new scan. Whatever it does not keep is cancelled; what has not started
    /// yet starts under the new one.
    pub(super) fn renew(&self, scan: &Arc<Epoch>, keep: impl Fn(&Arc<Key>) -> bool) {
        let mut state = self.shared.state.lock().unwrap();
        state.cancel(|key| !keep(key));
        for job in &mut state.queue {
            job.epoch = scan.clone();
        }
    }

    pub(super) fn clear(&self) {
        self.shared.state.lock().unwrap().cancel(|_| true);
    }

    pub(super) fn drain(&self) -> Vec<Result> {
        std::mem::take(&mut self.shared.state.lock().unwrap().done)
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> (usize, usize) {
        let state = self.shared.state.lock().unwrap();
        (state.active.len(), state.queue.len())
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        state.closed = true;
        state.cancel(|_| true);
        self.shared.ready.notify_all();
    }
}

impl Shared {
    fn run(&self) {
        loop {
            let mut state = self.state.lock().unwrap();
            while state.queue.is_empty() && !state.closed {
                state = self.ready.wait(state).unwrap();
            }
            let Some(job) = state.queue.pop_front() else {
                return;
            };
            let stop = Arc::new(AtomicBool::new(false));
            state.active.push((job.key.clone(), stop.clone()));
            drop(state);

            // A reader panic must not strand a reservation or lose a worker.
            let mut done = Done::Refused;
            let ran = catch_unwind(AssertUnwindSafe(|| {
                let source = &*self.source;
                source.run(&mut || done = job.load(source, &stop))
            }));
            if !matches!(ran, Ok(Ok(()))) {
                done = Done::Refused;
            }
            let (key, scan) = (job.key, job.epoch.number);
            let mut state = self.state.lock().unwrap();
            // By flag, not key: a cancelled recheck shares its key with the next.
            state.active.retain(|(_, s)| !Arc::ptr_eq(s, &stop));
            if stop.load(Ordering::Relaxed) {
                continue;
            }
            let wake = state.done.is_empty();
            state.done.push((key, scan, done));
            drop(state);
            if wake {
                let _ = catch_unwind(AssertUnwindSafe(|| (self.wake)()));
            }
        }
    }
}
