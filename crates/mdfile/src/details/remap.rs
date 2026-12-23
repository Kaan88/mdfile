//! One lazy FIFO per pane. The active pane retains remaps until their exact
//! run storage is known. Bookmark jobs only own tightly packed selections.
use mdfile_core::listing::{Remap, Snapshot, StreamRows};
use mdshared_ui::select::Selection;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, Weak,
    mpsc::{self, Receiver, SyncSender},
};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicUsize, Ordering},
};

const INLINE: usize = 256;

pub(super) enum SaveRows {
    Committed(Snapshot),
    Stream(StreamRows),
    /// Only the pane's own rows have a plain name. Nested ones go in a mark.
    Tree(Arc<super::tree::Frame>),
}

impl SaveRows {
    fn name(&self, i: usize) -> Option<&std::ffi::OsStr> {
        match self {
            Self::Committed(rows) => rows.entry(i).map(|entry| entry.name),
            Self::Stream(rows) => rows.name(i),
            Self::Tree(frame) => frame.root_name(i),
        }
    }
}

type Job = Box<dyn FnOnce() + Send>;
struct Pending {
    _live: Arc<()>,
    result: Receiver<(Selection, usize)>,
}

// Retain just the selected names, not a directory snapshot per visit.
// Packed native units keep dropping a whole visit constant-time.
type Slot = Mutex<Option<Payload>>;
pub(super) struct Saved(Arc<Slot>);
enum Payload {
    Small(Names),
    Large(Receiver<Option<Names>>),
}

// One per pane. A charge travels with the data through a queued job, a
// channel result and a restore in progress. Only slot ownership and accounting
// use locks, never enumeration, packing, restoration or a blocking receive.
struct Budget {
    limit: usize,
    used: Arc<AtomicUsize>,
    oldest: Mutex<VecDeque<Weak<Slot>>>,
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            limit: 16 * 1024 * 1024,
            used: Default::default(),
            oldest: Default::default(),
        }
    }
}
struct Charge {
    bytes: usize,
    used: Arc<AtomicUsize>,
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}
impl Budget {
    fn reserve(&self, bytes: usize, slot: &Weak<Slot>) -> Option<Charge> {
        if bytes > self.limit {
            return None;
        }
        let mut queue = self.oldest.lock().unwrap();
        queue.retain(|entry| entry.strong_count() > 0);
        while self.used.load(Ordering::Relaxed) > self.limit - bytes {
            if queue.front()?.ptr_eq(slot) {
                return None;
            }
            if let Some(old) = queue.pop_front()?.upgrade() {
                old.lock().unwrap().take();
            }
        }
        if !queue.iter().any(|s| s.ptr_eq(slot)) {
            queue.push_back(slot.clone());
        }
        self.used.fetch_add(bytes, Ordering::Relaxed);
        Some(Charge {
            bytes,
            used: self.used.clone(),
        })
    }
}

#[cfg(windows)]
type Unit = u16;
#[cfg(unix)]
type Unit = u8;
type Offset = (usize, usize, usize);

// Two passes, both on the worker for large selections. Never grow a Vec
// past the reservation.
struct Size {
    units: usize,
    count: usize,
    bytes: usize,
}
impl Size {
    fn measure(value: &Selection, rows: &SaveRows) -> Self {
        let mut units = 0;
        let mut count = 0;
        for i in value.iter().chain(value.cursor()).chain(value.anchor()) {
            if let Some(name) = rows.name(i) {
                #[cfg(windows)]
                {
                    units += name.encode_wide().count();
                }
                #[cfg(unix)]
                {
                    units += name.as_bytes().len();
                }
                count += 1;
            }
        }
        let bytes =
            units * size_of::<Unit>() + count * size_of::<Offset>() + size_of_val(value.ranges());
        Self {
            units,
            count,
            bytes,
        }
    }
}
pub(super) struct Names {
    value: Selection,
    names: Vec<Unit>,
    offsets: Vec<Offset>,
    _charge: Charge,
}
impl Names {
    fn capture(value: Selection, rows: &SaveRows, size: Size, mut charge: Charge) -> Option<Self> {
        if size.bytes > charge.bytes {
            return None;
        }
        charge
            .used
            .fetch_sub(charge.bytes - size.bytes, Ordering::Relaxed);
        charge.bytes = size.bytes;
        let mut names = Vec::with_capacity(size.units);
        let mut offsets = Vec::with_capacity(size.count);
        for i in value.iter().chain(value.cursor()).chain(value.anchor()) {
            if let Some(name) = rows.name(i) {
                let start = names.len();
                #[cfg(windows)]
                names.extend(name.encode_wide());
                #[cfg(unix)]
                names.extend_from_slice(name.as_bytes());
                offsets.push((i, start, names.len()));
            }
        }
        offsets.sort_unstable_by_key(|t| t.0);
        Some(Self {
            value,
            names,
            offsets,
            _charge: charge,
        })
    }
    fn restore(mut self, rows: &Snapshot, folder: PathBuf) -> Selection {
        self.value.remap(|i| {
            let n = self.offsets.binary_search_by_key(&i, |t| t.0).ok()?;
            let (_, a, b) = self.offsets[n];
            #[cfg(windows)]
            let name = std::ffi::OsString::from_wide(&self.names[a..b]);
            #[cfg(unix)]
            let name = std::ffi::OsStr::from_bytes(&self.names[a..b]);
            rows.row_of(&folder.join(name))
        });
        self.value
    }
}
#[derive(Default)]
pub(super) struct Selected {
    budget: Arc<Budget>,
    packing: Weak<()>,
    queued_stream: Weak<Mutex<Option<Job>>>,
    count: std::cell::Cell<Option<usize>>,
    #[cfg(test)]
    pub scans: std::cell::Cell<usize>,
    pub value: Selection,
    tight: bool,
    worker: Option<SyncSender<Job>>,
    pending: Option<Pending>,
    pub error: Option<&'static str>,
}

fn mapped(
    mut value: Selection,
    maps: Vec<Remap>,
    cancelled: impl Fn() -> bool,
) -> Option<Selection> {
    // The expensive part is exact-name lookup. Stop enumerating as soon
    // as a replacing click or navigation makes this result obsolete.
    let lookup = |i| maps.iter().try_fold(i, |row, map| map.get(row));
    let mut mapped = Vec::new();
    for i in value.iter() {
        if cancelled() {
            break;
        }
        mapped.push((i, lookup(i)));
    }
    if cancelled() {
        return None;
    }
    // Selection::remap requests each selected index in order, then the
    // independent cursor and anchor. Reuse lookups, not paths or names.
    let index = std::cell::Cell::new(0);
    value.remap(|row| {
        let n = index.get();
        index.set(n + 1);
        match mapped.get(n) {
            Some(&(i, result)) if i == row => result,
            _ => lookup(row),
        }
    });
    Some(value)
}

impl Selected {
    #[cfg(test)]
    pub(super) fn pause_worker(&mut self) -> std::sync::mpsc::SyncSender<()> {
        let (send, receive) = mpsc::sync_channel(1);
        self.submit(Box::new(move || {
            let _ = receive.recv_timeout(std::time::Duration::from_secs(10));
        }));
        send
    }
    #[cfg(test)]
    pub(super) fn budget_limit(&mut self, bytes: usize) {
        Arc::get_mut(&mut self.budget).unwrap().limit = bytes;
    }
    #[cfg(test)]
    pub(super) fn charged(&self) -> usize {
        self.budget.used.load(Ordering::Relaxed)
    }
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
        self.tight = false;
        self.count.set(None);
        self.pending = None;
        self.error = None;
        &mut self.value
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn packing(&self) -> bool {
        self.packing.strong_count() > 0
    }

    /// A restore submitted during packing must still use the original FIFO.
    pub fn release_worker(&mut self) -> bool {
        if self.pending() || self.packing() {
            return false;
        }
        self.worker = None;
        true
    }

    #[cfg(test)]
    pub fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    // Vec capacity is private to Selection. Cloning its runs strips spare
    // capacity, including after a fragmented selection collapses to Ctrl+A.
    // Do large copies on the active pane's worker before charging a bookmark.
    pub fn prepare_save(&mut self) -> bool {
        if self.pending() || self.packing() {
            return false;
        }
        if !self.tight && self.value.ranges().len() > INLINE {
            let value = std::mem::take(&mut self.value);
            self.count.set(None);
            self.background(move |_| Some(value));
            return false;
        }
        true
    }

    /// False means the remap failed; dependent input has no valid base.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else { return true };
        match rx.result.try_recv() {
            Ok((value, count)) => {
                self.count.set(Some(count));
                self.value = value;
                self.tight = true;
            }
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(_) => {
                self.error = Some("Selection worker stopped · Select items again");
                self.pending = None;
                return false;
            }
        }
        self.pending = None;
        true
    }

    pub fn remap(&mut self, maps: Vec<Remap>) {
        self.tight = false;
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
        let value = std::mem::take(&mut self.value);
        self.background(move |cancelled| mapped(value, maps, cancelled));
    }

    /// Apply an arbitrary remap, off the UI thread for a large selection.
    pub(super) fn remap_with(&mut self, map: impl FnOnce(&mut Selection) + Send + 'static) {
        self.tight = false;
        self.count.set(None);
        debug_assert!(!self.pending());
        if self.value.iter().nth(INLINE).is_none() {
            map(&mut self.value);
            return;
        }
        let mut value = std::mem::take(&mut self.value);
        self.background(move |cancelled| {
            if cancelled() {
                return None;
            }
            map(&mut value);
            Some(value)
        });
    }

    pub fn save(&mut self, rows: &Snapshot) -> Saved {
        self.save_rows(SaveRows::Committed(rows.clone()))
    }

    pub(super) fn save_rows(&mut self, rows: SaveRows) -> Saved {
        debug_assert!(!self.pending());
        let slot = Saved(Arc::new(Mutex::new(None)));
        let weak = Arc::downgrade(&slot.0);
        let value = std::mem::take(&mut self.value);
        let tighten_on_worker = !self.tight && value.ranges().len() > INLINE;
        let value = if self.tight || tighten_on_worker {
            value
        } else {
            debug_assert!(value.ranges().len() <= INLINE);
            value.clone()
        };
        if value.iter().nth(INLINE).is_none() {
            let size = Size::measure(&value, &rows);
            if let Some(charge) = self.budget.reserve(size.bytes, &weak) {
                let names = Names::capture(value, &rows, size, charge);
                *slot.0.lock().unwrap() = names.map(Payload::Small);
            }
            return slot;
        }
        let Some(mut charge) = self.budget.reserve(size_of_val(value.ranges()), &weak) else {
            return slot;
        };
        let stream = matches!(rows, SaveRows::Stream(_));
        let budget = self.budget.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        *slot.0.lock().unwrap() = Some(Payload::Large(rx));
        let packing = self.packing.upgrade().unwrap_or_default();
        self.packing = Arc::downgrade(&packing);
        let pack: Job = Box::new(move || {
            let _packing = packing;
            // Restore may already have moved the receiver out of its slot
            // and queued it behind us; the weak slot is only for budgeting.
            let value = if tighten_on_worker {
                value.clone()
            } else {
                value
            };
            let size = Size::measure(&value, &rows);
            // Grow only by the actual packed size, not by a speculative
            // maximum that could evict the very visit we're returning to.
            if size.bytes > budget.limit {
                let _ = tx.try_send(None);
                return;
            }
            if size.bytes > charge.bytes {
                let Some(mut extra) = budget.reserve(size.bytes - charge.bytes, &weak) else {
                    let _ = tx.try_send(None);
                    return;
                };
                charge.bytes += std::mem::take(&mut extra.bytes);
            }
            let names = Names::capture(value, &rows, size, charge);
            drop(rows);
            let _ = tx.try_send(names);
        });
        if stream {
            self.submit_stream(pack);
        } else {
            self.submit(pack);
        }
        slot
    }

    // Ordinary travel waits for packing. Repeated suspensions of the same
    // unfinished visit can instead replace its queued provisional source.
    // Keep the FIFO position (before any restore), never the older stream.
    fn submit_stream(&mut self, pack: Job) {
        if let Some(queued) = self.queued_stream.upgrade() {
            let mut slot = queued.lock().unwrap();
            if slot.is_some() {
                let superseded = slot.replace(pack);
                drop(slot);
                drop(superseded);
                return;
            }
        }
        // The worker already took the previous source, or there wasn't one.
        // Only the running pack and one waiting stream can own rows.
        let queued = Arc::new(Mutex::new(Some(pack)));
        self.queued_stream = Arc::downgrade(&queued);
        self.submit(Box::new(move || {
            let pack = queued.lock().unwrap().take().unwrap();
            pack();
        }));
    }

    pub fn restore(&mut self, saved: Saved, rows: &Snapshot, folder: PathBuf) {
        self.edit().reset();
        let payload = saved.0.lock().unwrap().take();
        match payload {
            None => {}
            Some(Payload::Small(names)) => self.value = names.restore(rows, folder),
            Some(Payload::Large(rx)) => {
                let rows = rows.clone();
                self.background(move |_| {
                    Some(
                        rx.try_recv()
                            .ok()?
                            .map_or_else(Selection::new, |names| names.restore(&rows, folder)),
                    )
                });
            }
        }
    }

    pub(super) fn background(
        &mut self,
        work: impl FnOnce(&dyn Fn() -> bool) -> Option<Selection> + Send + 'static,
    ) {
        let (tx, result) = mpsc::sync_channel(1);
        let live = Arc::new(());
        let token = Arc::downgrade(&live);
        self.pending = Some(Pending {
            _live: live,
            result,
        });
        self.submit(Box::new(move || {
            let cancelled = || token.strong_count() == 0;
            if !cancelled()
                && let Some(value) = work(&cancelled)
                && !cancelled()
            {
                let count = value.len();
                let _ = tx.try_send((value.clone(), count));
            }
        }));
    }

    fn submit(&mut self, job: Job) {
        if self.worker.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Job>(8);
            if std::thread::Builder::new()
                .name("details-remap".into())
                .spawn(move || {
                    for job in rx {
                        job();
                    }
                })
                .is_err()
            {
                self.error = Some("Cannot start selection worker · Select items again");
                self.value.reset();
                return;
            }
            self.worker = Some(tx);
        }
        match self.worker.as_ref().unwrap().try_send(job) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                self.error = Some("Selection worker busy · Select items again")
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.worker = None;
                self.error = Some("Selection worker stopped · Select items again");
            }
        }
    }
}
