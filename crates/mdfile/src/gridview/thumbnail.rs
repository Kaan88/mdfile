//! One UI-owned controller for the active grid. Only the reader can touch a file.

use self::workers::Workers;
use super::{CompactEntry, Kind, Picture, ReparseKind, Thumbnail, Thumbnails};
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

type Reader = dyn Fn(
        &Path,
        u64,
        Option<SystemTime>,
        Option<SystemTime>,
        usize,
        &dyn Fn() -> bool,
    ) -> io::Result<Vec<u8>>
    + Send
    + Sync;

#[derive(PartialEq, Eq)]
struct Key {
    // Path equality would collapse separators and `.` components.
    path: OsString,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    edge: u32,
    scale: u32,
    epoch: u64,
}

impl Key {
    fn square(&self) -> usize {
        4 * (self.edge as usize).pow(2)
    }

    fn load(&self, read: &Reader, cancelled: &AtomicBool) -> Option<Image> {
        let stop = || cancelled.load(Ordering::Relaxed);
        if stop() {
            return None;
        }
        let bytes = read(
            Path::new(&self.path),
            self.size,
            self.modified,
            self.created,
            MAX_ENCODED,
            &stop,
        )
        .ok()?;
        if stop() || bytes.len() as u64 != self.size || bytes.capacity() > MAX_ENCODED {
            return None;
        }
        let source = image::decode(&bytes, INPUT).ok()?;
        drop(bytes);
        if stop() {
            return None;
        }
        // Even a small first frame can own the entire canvas allocation.
        let thumb = source.scaled_to_fit(self.edge, self.edge)?;
        (!stop() && thumb.rgba.capacity() <= self.square()).then_some(thumb)
    }
}

enum State {
    Pending,
    Ready(Picture),
    Failed,
}

struct Slot {
    key: Arc<Key>,
    state: State,
    charge: usize,
    visible: bool,
}

pub(crate) struct Controller {
    pool: Workers,
    epoch: u64,
    folder: Option<PathBuf>,
    slots: VecDeque<Slot>,
    retained: usize,
    pending: usize,
}

impl Controller {
    pub(crate) fn new(read: Arc<Reader>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            pool: Workers::new(read, wake),
            epoch: 0,
            folder: None,
            slots: VecDeque::new(),
            retained: 0,
            pending: 0,
        }
    }

    /// Call for each installed local snapshot, even a refresh with identical
    /// stamps, folder and pane generation. The controller epoch is independent.
    pub(crate) fn activate(&mut self, folder: &Path) {
        self.retire();
        if folder.as_os_str().len() <= MAX_FOLDER {
            let folder = folder.to_owned();
            self.folder = (folder.capacity() <= MAX_FOLDER).then_some(folder);
        }
    }

    pub(crate) fn retire(&mut self) {
        self.epoch += 1;
        self.pool.clear();
        self.folder = None;
        self.slots.clear();
        self.retained = 0;
        self.pending = 0;
    }

    pub(crate) fn invalidate(&mut self, path: &Path) {
        for i in (0..self.slots.len()).rev() {
            if self.slots[i].key.path == path.as_os_str() {
                self.remove(i);
            }
        }
    }

    fn remove(&mut self, i: usize) {
        let slot = self.slots.remove(i).unwrap();
        if matches!(slot.state, State::Pending) {
            self.pool.cancel(|key| Arc::ptr_eq(key, &slot.key));
            self.pending -= 1;
        }
        self.retained -= slot.charge;
    }

    /// Drain on wake; redraw if anything changed (including a failure).
    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        for (key, image) in self.pool.drain() {
            // Match this admission, not even a subsequent equal key.
            let Some(slot) = self.slots.iter_mut().find(|s| Arc::ptr_eq(&s.key, &key)) else {
                continue;
            };
            self.pending -= 1;
            self.retained -= slot.charge;
            slot.charge = key.path.capacity();
            slot.state = match image {
                Some(image) => {
                    // Grid fits into the requested device square. At cd17c64e
                    // prepare_image reserves exactly 4 * rounded_w * rounded_h.
                    slot.charge += image.rgba.capacity() + key.square();
                    State::Ready(Picture::new(image))
                }
                None => State::Failed,
            };
            self.retained += slot.charge;
            changed = true;
        }
        changed
    }

    /// One adapter per complete visible draw. Pass the painter's exact scale.
    pub(crate) fn frame(&mut self, scale: f32) -> Frame<'_> {
        self.poll();
        for slot in &mut self.slots {
            slot.visible = false;
        }
        Frame {
            controller: self,
            scale,
        }
    }

    fn lookup(&mut self, key: Key) -> Thumbnail<'_> {
        if let Some(i) = self.slots.iter().position(|s| *s.key == key) {
            let mut hit = self.slots.remove(i).unwrap();
            hit.visible = true;
            self.slots.push_back(hit);
            return match &mut self.slots.back_mut().unwrap().state {
                State::Ready(pic) => Thumbnail::Ready(pic),
                State::Pending => Thumbnail::Pending,
                State::Failed => Thumbnail::Icon,
            };
        }

        // Charge before submit: queued, running and undrained share one
        // limit and reserve both pixel buffers. Never evict this paint's hits.
        let charge = key.path.capacity() + 2 * key.square();
        if self.pending == OUTSTANDING {
            return Thumbnail::Pending;
        }
        while self.slots.len() == SLOTS || self.retained + charge > BUDGET {
            let Some(i) = self.slots.iter().position(|s| !s.visible) else {
                return if self.pending > 0 {
                    Thumbnail::Pending
                } else {
                    Thumbnail::Icon
                };
            };
            self.remove(i);
        }
        let key = Arc::new(key);
        let (state, charge, result) = if self.pool.submit(key.clone()) {
            self.pending += 1;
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
            epoch: self.controller.epoch,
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
        c.slots.retain(|slot| {
            if slot.visible || !matches!(slot.state, State::Pending) {
                return true;
            }
            c.pending -= 1;
            c.retained -= slot.charge;
            false
        });
    }

    fn request(&mut self, _: usize, entry: &CompactEntry<'_>, edge: u32) -> Thumbnail<'_> {
        match self.key(entry, edge) {
            Some(key) => self.controller.lookup(key),
            None => Thumbnail::Icon,
        }
    }
}
