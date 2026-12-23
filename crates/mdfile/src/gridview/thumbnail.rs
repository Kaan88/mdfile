//! One UI-owned controller for the active grid. Only the source can touch a file.

use self::workers::Workers;
use super::{CompactEntry, Kind, Picture, ReparseKind, Thumbnail, Thumbnails};
use mdfile_core::listing::Touched;
use mdfile_win::thumbnail::{FileIdentity, Listed};
use mdshared_text::image::{self, Image, Limits};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

#[cfg(test)]
mod tests;
mod workers;

const MAX_FOLDER: usize = 100_000;
const MAX_NAME: usize = 1024;
const MAX_PATH: usize = MAX_FOLDER + 1 + MAX_NAME;
// A cancelled read can outlive eviction on each worker. Reserve its key
// independently of the live slots, even across repeated epoch changes.
const BUDGET: usize = 24_000_000 - MAX_FOLDER - 2 * MAX_PATH - 96_000;
const _: () = assert!(BUDGET + MAX_FOLDER + 2 * MAX_PATH + 96_000 <= 24_000_000);
const SLOTS: usize = 256;
const OUTSTANDING: usize = 16;
const MAX_EDGE: u32 = 768;
const MAX_ENCODED: usize = 4_000_000;
const INPUT: Limits = Limits::new(8192, 4_000_000);

/// File access, called on a worker only. Both calls must refuse anything but
/// the listed local file itself, and must never fetch a cloud file.
pub(crate) trait Source: Send + Sync {
    /// Run one whole job, decoding included, at low priority. An error
    /// discards its result.
    fn run(&self, job: &mut dyn FnMut()) -> io::Result<()>;

    fn read(
        &self,
        file: &Listed<'_>,
        max: usize,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<(Vec<u8>, FileIdentity)>;

    /// Is it still the file that was read? Does not open it.
    fn recheck(
        &self,
        file: &Listed<'_>,
        was: &FileIdentity,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<()>;
}

/// The production source. Refuses everything outside Windows.
pub(crate) struct Local;

impl Source for Local {
    fn run(&self, job: &mut dyn FnMut()) -> io::Result<()> {
        mdfile_win::thumbnail::background(job)
    }

    fn read(
        &self,
        file: &Listed<'_>,
        max: usize,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<(Vec<u8>, FileIdentity)> {
        mdfile_win::thumbnail::read_listed(file, max, stop)
    }

    fn recheck(
        &self,
        file: &Listed<'_>,
        was: &FileIdentity,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        mdfile_win::thumbnail::recheck(file, was, stop)
    }
}

/// What a listed row and its cell ask for. No epoch: every new epoch cancels
/// the admissions of the last one, and results match by `Arc`, not by value.
#[derive(PartialEq, Eq)]
struct Key {
    // Path equality would collapse separators and `.` components.
    path: OsString,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    edge: u32,
    scale: u32,
}

impl Key {
    fn square(&self) -> usize {
        4 * (self.edge as usize).pow(2)
    }
}

/// One scan of the active folder.
struct Epoch {
    number: u64,
    /// No later than the start of the scan.
    scanned: SystemTime,
    /// Set as soon as the drive changes, before the window hears of it.
    gone: Arc<AtomicBool>,
}

struct Job {
    key: Arc<Key>,
    epoch: Arc<Epoch>,
    /// Compare with this file instead of reading.
    was: Option<FileIdentity>,
}

enum Done {
    Image(Image, FileIdentity),
    /// Read, but not a picture we can show.
    Blank(FileIdentity),
    Same,
    Refused,
}

impl Job {
    fn load(&self, source: &dyn Source, cancelled: &AtomicBool) -> Done {
        let stop = || cancelled.load(Ordering::Relaxed) || self.epoch.gone.load(Ordering::Acquire);
        if stop() {
            return Done::Refused;
        }
        let key = &self.key;
        let file = Listed {
            path: Path::new(&key.path),
            size: key.size,
            modified: key.modified,
            created: key.created,
            scanned: self.epoch.scanned,
        };
        if let Some(was) = &self.was {
            return match source.recheck(&file, was, &stop) {
                Ok(()) if !stop() => Done::Same,
                _ => Done::Refused,
            };
        }
        let Ok((bytes, id)) = source.read(&file, MAX_ENCODED, &stop) else {
            return Done::Refused;
        };
        if stop() || bytes.len() as u64 != key.size || bytes.capacity() > MAX_ENCODED {
            return Done::Refused;
        }
        let Ok(source) = image::decode(&bytes, INPUT) else {
            return Done::Blank(id);
        };
        drop(bytes);
        if stop() {
            return Done::Refused;
        }
        // Even a small first frame can own the entire canvas allocation.
        let thumb = source
            .scaled_to_fit(key.edge, key.edge)
            .filter(|thumb| thumb.rgba.capacity() <= key.square());
        match thumb {
            _ if stop() => Done::Refused,
            Some(thumb) => Done::Image(thumb, id),
            None => Done::Blank(id),
        }
    }
}

enum State {
    /// First read.
    Pending,
    Ready(Picture),
    /// No picture: refused if nothing was `seen`, otherwise not decodable.
    Failed,
    /// A refused file, read again behind its icon.
    Retry,
}

struct Slot {
    key: Arc<Key>,
    state: State,
    charge: usize,
    visible: bool,
    /// The file behind a picture, or behind bytes that did not decode.
    seen: Option<FileIdentity>,
    /// Last epoch in which `seen` was the listed file.
    proved: u64,
    checking: bool,
}

impl Slot {
    fn reading(&self) -> bool {
        matches!(self.state, State::Pending | State::Retry)
    }
}

pub(crate) struct Controller {
    pool: Workers,
    epoch: u64,
    scan: Arc<Epoch>,
    folder: Option<PathBuf>,
    slots: VecDeque<Slot>,
    retained: usize,
    budget: usize,
    /// Reads and rechecks that have not been drained.
    pending: usize,
    /// A frame drained results that its own clip may have hidden.
    unseen: bool,
}

impl Controller {
    pub(crate) fn with_source(
        source: Arc<dyn Source>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            pool: Workers::new(source, wake),
            epoch: 0,
            scan: Arc::new(Epoch {
                number: 0,
                scanned: SystemTime::UNIX_EPOCH,
                gone: Arc::default(),
            }),
            folder: None,
            slots: VecDeque::new(),
            retained: 0,
            budget: BUDGET,
            pending: 0,
            unseen: false,
        }
    }

    /// Start afresh on a confirmed local folder. `scanned` is no later than
    /// the start of the scan behind its rows; `gone` retires its drive.
    pub(crate) fn open(&mut self, folder: &Path, scanned: SystemTime, gone: Arc<AtomicBool>) {
        self.retire();
        self.scan = Arc::new(Epoch {
            number: self.epoch,
            scanned,
            gone,
        });
        if folder.as_os_str().len() <= MAX_FOLDER {
            let folder = folder.to_owned();
            self.folder = (folder.capacity() <= MAX_FOLDER).then_some(folder);
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.folder.is_some()
    }

    /// Drop every picture and all work.
    pub(crate) fn retire(&mut self) {
        self.folder = None;
        self.epoch += 1;
        self.pool.clear();
        self.slots.clear();
        self.retained = 0;
        self.pending = 0;
    }

    /// A new scan of the same folder, even one with identical rows. A picture
    /// stays only until its file is compared again. A read already running goes
    /// on under the older scan's stricter bound, or a busy folder could restart
    /// it for ever; its result is compared like any other older picture.
    pub(crate) fn refresh(&mut self, scanned: SystemTime) {
        self.epoch += 1;
        self.scan = Arc::new(Epoch {
            number: self.epoch,
            scanned,
            gone: self.scan.gone.clone(),
        });
        for slot in &mut self.slots {
            slot.checking = false;
        }
        let slots = &self.slots;
        self.pool.renew(&self.scan, |key| {
            slots
                .iter()
                .any(|s| s.reading() && Arc::ptr_eq(&s.key, key))
        });
        self.pending = slots.iter().filter(|s| s.reading()).count();
    }

    /// The watch saw a change. What it named, or everything if it could not
    /// say, stops showing now, before the refresh that will follow.
    pub(crate) fn touch(&mut self, touched: &Touched) {
        if touched.all {
            for i in (0..self.slots.len()).rev() {
                self.expire(i);
            }
        }
        for path in &touched.paths {
            self.invalidate(path);
        }
    }

    pub(crate) fn invalidate(&mut self, path: &Path) {
        for i in (0..self.slots.len()).rev() {
            if self.slots[i].key.path == path.as_os_str() {
                self.expire(i);
            }
        }
    }

    /// What is known about this file no longer holds. A picture goes; an icon
    /// stays an icon until another read has something better.
    fn expire(&mut self, i: usize) {
        if !matches!(self.slots[i].state, State::Failed | State::Retry) {
            self.remove(i);
            return;
        }
        self.halt(i);
        let slot = &mut self.slots[i];
        self.retained -= slot.charge;
        slot.charge = slot.key.path.capacity();
        self.retained += slot.charge;
        slot.state = State::Failed;
        slot.seen = None;
        slot.proved = 0;
        slot.checking = false;
    }

    fn halt(&mut self, i: usize) {
        let slot = &self.slots[i];
        if slot.checking || slot.reading() {
            self.pool.cancel(|key| Arc::ptr_eq(key, &slot.key));
            self.pending -= 1;
        }
    }

    fn remove(&mut self, i: usize) {
        self.halt(i);
        self.retained -= self.slots.remove(i).unwrap().charge;
    }

    /// Drain on wake. Redraw the whole pane if true: something changed, here or
    /// in a frame that may have painted only another part of the window.
    pub(crate) fn changed(&mut self) -> bool {
        self.poll() | std::mem::take(&mut self.unseen)
    }

    /// Drain; true if anything changed (including a failure).
    fn poll(&mut self) -> bool {
        if self.active() && self.scan.gone.load(Ordering::Acquire) {
            self.retire();
            return true;
        }
        let mut changed = false;
        for (key, scan, done) in self.pool.drain() {
            // Match this admission, not even a subsequent equal key.
            let Some(i) = self.slots.iter().position(|s| Arc::ptr_eq(&s.key, &key)) else {
                continue;
            };
            changed = true;
            self.pending -= 1;
            let slot = &mut self.slots[i];
            if std::mem::take(&mut slot.checking) {
                if matches!(done, Done::Same) {
                    slot.proved = scan;
                } else {
                    // Another file, or no longer provable. Read it again.
                    self.expire(i);
                }
                continue;
            }
            self.retained -= slot.charge;
            slot.charge = key.path.capacity();
            (slot.state, slot.seen) = match done {
                Done::Image(image, id) => {
                    // Grid fits into the requested device square. At 480d3c9b
                    // prepare_image reserves exactly 4 * rounded_w * rounded_h.
                    slot.charge += image.rgba.capacity() + key.square();
                    (State::Ready(Picture::new(image)), Some(id))
                }
                Done::Blank(id) => (State::Failed, Some(id)),
                Done::Same | Done::Refused => (State::Failed, None),
            };
            slot.proved = scan;
            self.retained += slot.charge;
        }
        changed
    }

    /// One adapter per complete visible draw. Pass the painter's exact scale.
    pub(crate) fn frame(&mut self, scale: f32) -> Frame<'_> {
        self.unseen |= self.poll();
        for slot in &mut self.slots {
            slot.visible = false;
        }
        Frame {
            controller: self,
            scale,
        }
    }

    fn submit(&mut self, key: Arc<Key>, was: Option<FileIdentity>) -> bool {
        let job = Job {
            key,
            epoch: self.scan.clone(),
            was,
        };
        let sent = self.pool.submit(job);
        self.pending += usize::from(sent);
        sent
    }

    /// Halve what may be kept while another controller works beside this one.
    pub(crate) fn share(&mut self, shared: bool) {
        self.budget = if shared { BUDGET / 2 } else { BUDGET };
        self.make_room(usize::MAX, 0);
    }

    /// Evict pictures that this paint does not show until `charge` fits.
    fn make_room(&mut self, slots: usize, charge: usize) -> bool {
        while self.slots.len() > slots || self.retained + charge > self.budget {
            let Some(i) = self.slots.iter().position(|s| !s.visible) else {
                return false;
            };
            self.remove(i);
        }
        true
    }

    fn lookup(&mut self, key: Key) -> Thumbnail<'_> {
        if let Some(i) = self.slots.iter().position(|s| *s.key == key) {
            let mut hit = self.slots.remove(i).unwrap();
            hit.visible = true;
            // Compare or retry once per scan, and only what is on screen. A full
            // queue leaves the rest for the redraw that follows its next result.
            let due = hit.proved != self.epoch
                && !hit.checking
                && !hit.reading()
                && self.pending < OUTSTANDING;
            if due && let Some(was) = hit.seen {
                hit.checking = self.submit(hit.key.clone(), Some(was));
                if !hit.checking {
                    self.retained -= hit.charge;
                    return Thumbnail::Icon;
                }
            }
            let again = (due && hit.seen.is_none()).then(|| hit.key.clone());
            self.slots.push_back(hit);
            if let Some(key) = again {
                let pixels = 2 * key.square();
                if self.make_room(SLOTS, pixels) && self.submit(key, None) {
                    self.retained += pixels;
                    let slot = self.slots.back_mut().unwrap();
                    slot.charge += pixels;
                    slot.state = State::Retry;
                }
            }
            return match &mut self.slots.back_mut().unwrap().state {
                State::Ready(pic) => Thumbnail::Ready(pic),
                State::Pending => Thumbnail::Pending,
                State::Failed | State::Retry => Thumbnail::Icon,
            };
        }

        // Charge before submit: queued, running and undrained share one
        // limit and reserve both pixel buffers. Never evict this paint's hits.
        let charge = key.path.capacity() + 2 * key.square();
        if self.pending == OUTSTANDING {
            return Thumbnail::Pending;
        }
        if !self.make_room(SLOTS - 1, charge) {
            return if self.pending > 0 {
                Thumbnail::Pending
            } else {
                Thumbnail::Icon
            };
        }
        let key = Arc::new(key);
        let (state, charge, result) = if self.submit(key.clone(), None) {
            (State::Pending, charge, Thumbnail::Pending)
        } else {
            (State::Failed, key.path.capacity(), Thumbnail::Icon)
        };
        self.retained += charge;
        self.slots.push_back(Slot {
            key,
            state,
            charge,
            visible: true,
            seen: None,
            proved: self.epoch,
            checking: false,
        });
        result
    }
}

pub(crate) struct Frame<'a> {
    controller: &'a mut Controller,
    scale: f32,
}

impl Frame<'_> {
    fn key(&self, entry: &CompactEntry<'_>, edge: u32) -> Option<Key> {
        let folder = self.controller.folder.as_ref()?;
        let name = Path::new(entry.name);
        let attrs = entry.attributes;
        if entry.kind != Kind::File
            || attrs.offline
            || attrs.placeholder
            || attrs.reparse != ReparseKind::None
            || !(1..=MAX_ENCODED as u64).contains(&entry.size)
            || !(1..=MAX_EDGE).contains(&edge)
            || !self.scale.is_finite()
            || self.scale <= 0.
            || entry.name.len() > MAX_NAME
            || name.file_name() != Some(entry.name)
            || entry
                .name
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b':'))
            || !name.extension().is_some_and(|ext| {
                ["png", "jpg", "jpeg"]
                    .iter()
                    .any(|s| ext.eq_ignore_ascii_case(s))
            })
        {
            return None;
        }
        // Path::join can double a long parent's capacity for one short leaf.
        let mut path = PathBuf::with_capacity(folder.as_os_str().len() + 1 + entry.name.len());
        path.push(folder);
        path.push(name);
        path.shrink_to_fit();
        if path.capacity() > MAX_PATH {
            return None;
        }
        Some(Key {
            path: path.into_os_string(),
            size: entry.size,
            modified: entry.modified,
            created: entry.created,
            edge,
            scale: self.scale.to_bits(),
        })
    }
}

impl Thumbnails for Frame<'_> {
    fn mark_visible(&mut self, entry: &CompactEntry<'_>, edge: u32) {
        if let Some(key) = self.key(entry, edge)
            && let Some(slot) = self.controller.slots.iter_mut().find(|s| *s.key == key)
        {
            slot.visible = true;
        }
    }

    fn finish_visibility(&mut self) {
        let c = &mut self.controller;
        if c.pending == 0 {
            return;
        }
        // Prune the FIFO under one lock so the next free worker can go
        // straight to visible work. Off-screen cache hits remain reusable.
        c.pool.cancel(|key| {
            !c.slots
                .iter()
                .any(|s| s.visible && Arc::ptr_eq(&s.key, key))
        });
        c.slots.retain_mut(|slot| {
            if slot.visible {
                return true;
            }
            if std::mem::take(&mut slot.checking) {
                c.pending -= 1;
                return true;
            }
            if !slot.reading() {
                return true;
            }
            c.pending -= 1;
            c.retained -= slot.charge;
            if matches!(slot.state, State::Pending) {
                return false;
            }
            slot.state = State::Failed;
            slot.charge = slot.key.path.capacity();
            c.retained += slot.charge;
            true
        });
    }

    fn request(&mut self, _: usize, entry: &CompactEntry<'_>, edge: u32) -> Thumbnail<'_> {
        match self.key(entry, edge) {
            Some(key) => self.controller.lookup(key),
            None => Thumbnail::Icon,
        }
    }
}
