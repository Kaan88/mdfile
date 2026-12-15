//! Search in small slices, including commits containing multiple characters.
//! Restart an interrupted scan on a new view, and discard it on focus loss.
//! A queued character starts from the preceding match, even for "sss".
use super::*;
use mdshared_ui::menu::same_letter;
use std::{collections::VecDeque, time::Duration};

const MAX_PREFIX: usize = 512;
const SLICE: usize = 4096;

#[derive(Default)]
pub(super) struct Jump {
    prefix: TypeAhead,
    input: VecDeque<(char, Instant)>,
    scan: Option<Scan>,
    last: Option<Instant>,
    restarted: bool,
}

struct Scan {
    word: String,
    next: usize,
    remaining: usize,
}

impl Jump {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn pending(&self) -> bool {
        self.scan.is_some() || !self.input.is_empty()
    }

    pub fn refresh(&mut self, count: usize, cursor: Option<usize>) {
        if count == 0 {
            self.scan = None;
            self.restarted = false;
            return;
        }
        if let Some(scan) = &mut self.scan {
            scan.remaining = count;
            scan.next = cursor.map_or(0, |i| {
                (i + usize::from(scan.word.chars().count() == 1)) % count
            });
            self.restarted = true;
        }
    }

    // Let a restarted scan finish before applying another watcher refresh.
    pub fn blocks_listing(&self) -> bool {
        self.restarted && self.scan.is_some()
    }

    pub fn push(&mut self, text: &str, now: Instant) {
        if self
            .last
            .is_some_and(|at| now.saturating_duration_since(at) > TypeAhead::PAUSE)
        {
            self.reset();
        }
        self.last = Some(now);
        self.input.extend(
            text.chars()
                .take(MAX_PREFIX - self.input.len())
                .filter(|c| !c.is_control())
                .map(|c| (c, now)),
        );
    }

    pub fn step<'a>(
        &mut self,
        count: usize,
        cursor: Option<usize>,
        label: impl Fn(usize) -> std::borrow::Cow<'a, str>,
    ) -> Option<usize> {
        let mut found = None;
        let start = Instant::now();
        if count == 0 {
            self.reset();
            return None;
        }
        for n in 0..SLICE {
            if n % 64 == 0 && start.elapsed() >= Duration::from_millis(2) {
                break;
            }
            if self.scan.is_none() {
                let Some((ch, at)) = self.input.pop_front() else {
                    break;
                };
                if self.prefix.typed().len() >= MAX_PREFIX {
                    self.prefix.reset();
                }
                self.prefix.key(ch, at, 0, None, |_| "");
                let typed = self.prefix.typed();
                let Some(first) = typed.chars().next() else {
                    continue;
                };
                let cycle = typed.chars().all(|c| same_letter(first, c));
                let from = found
                    .or(cursor)
                    .map_or(0, |i| (i + usize::from(cycle)) % count);
                self.scan = Some(Scan {
                    word: if cycle {
                        first.to_string()
                    } else {
                        typed.to_owned()
                    },
                    next: from,
                    remaining: count,
                });
            }
            let scan = self.scan.as_mut().unwrap();
            let row = scan.next;
            let text = label(row);
            let mut chars = text.chars();
            if scan
                .word
                .chars()
                .all(|c| chars.next().is_some_and(|l| same_letter(l, c)))
            {
                found = Some(row);
                self.scan = None;
                self.restarted = false;
            } else {
                scan.next = (row + 1) % count;
                scan.remaining -= 1;
                if scan.remaining == 0 {
                    self.scan = None;
                    self.restarted = false;
                    // No extension of an unmatched prefix can match. Still
                    // advance the toolkit prefix for the next input event.
                    while let Some((ch, at)) = self.input.pop_front() {
                        self.prefix.key(ch, at, 0, None, |_| "");
                    }
                }
            }
        }
        found
    }
}
