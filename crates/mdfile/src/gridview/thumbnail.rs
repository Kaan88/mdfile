//! One UI-owned controller for the active grid. Only the reader can touch a file.

use super::{CompactEntry, Kind, Picture, ReparseKind, Thumbnail, Thumbnails};
use mdshared_app::pool::{Pool, Token};
use mdshared_text::image::{self, Image, Limits};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

#[cfg(test)]
mod tests;

// Leave room for slot/key storage, pool bookkeeping and the active folder.
const BUDGET: usize = 24_000_000 - 256_000;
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

    fn load(&self, read: &Reader, token: &Token) -> Option<Image> {
        let stop = || token.cancelled();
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
    pool: Pool<Arc<Key>, Option<Image>>,
    read: Arc<Reader>,
    folder: Option<PathBuf>,
    slots: VecDeque<Slot>,
    retained: usize,
    pending: usize,
}

impl Controller {
    pub(crate) fn new(read: Arc<Reader>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            pool: Pool::new(2, wake),
            read,
            folder: None,
            slots: VecDeque::new(),
            retained: 0,
            pending: 0,
        }
    }

    /// Call for each installed local snapshot, even a refresh with identical
    /// stamps, folder and pane generation. The pool epoch is independent.
    pub(crate) fn activate(&mut self, folder: &Path) {
        self.retire();
        if folder.as_os_str().len() <= 100_000 {
            self.folder = Some(folder.to_owned());
        }
    }

    pub(crate) fn retire(&mut self) {
        self.pool.set_generation(self.pool.generation() + 1);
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
            self.pool.cancel(&slot.key);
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
            let Some(i) = self
                .slots
                .iter()
                .position(|s| !s.visible && matches!(s.state, State::Pending))
            else {
                return Thumbnail::Pending;
            };
            self.remove(i);
        }
        while self.slots.len() == SLOTS || self.retained + charge > BUDGET {
            if self.slots.front().is_none_or(|s| s.visible) {
                return if self.pending > 0 {
                    Thumbnail::Pending
                } else {
                    Thumbnail::Icon
                };
            }
            self.remove(0);
        }
        let key = Arc::new(key);
        let job = key.clone();
        let read = self.read.clone();
        let submitted = self.pool.submit(key.clone(), 0, key.epoch, move |token| {
            // Convert unwinding reader failures into ordinary negative hits;
            // a lost pool result would otherwise strand its reservation.
            catch_unwind(AssertUnwindSafe(|| job.load(&*read, token))).unwrap_or(None)
        });
        let (state, charge, result) = if matches!(submitted, Ok(true)) {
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

impl Thumbnails for Frame<'_> {
    fn request(&mut self, _: usize, entry: &CompactEntry<'_>, edge: u32) -> Thumbnail<'_> {
        let Some(folder) = &self.controller.folder else {
            return Thumbnail::Icon;
        };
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
            || entry.name.len() > 1024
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
            return Thumbnail::Icon;
        }
        self.controller.lookup(Key {
            path: folder.join(name).into_os_string(),
            size: entry.size,
            modified: entry.modified,
            created: entry.created,
            edge,
            scale: self.scale.to_bits(),
            epoch: self.controller.pool.generation(),
        })
    }
}
