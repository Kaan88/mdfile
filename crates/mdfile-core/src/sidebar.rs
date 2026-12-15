//! Process-wide M1 drive feed. Only the worker enumerates, probes and writes the cache.
//! The UI takes the newest complete set of rows, never a queue of deltas.

use crate::net::{DriveClassifier, DriveRemote, MappedDriveTable};
use mdshared_app::volumes::{self, VolumeEvent, VolumeProbe, VolumeWatcher};
pub use mdshared_app::volumes::{Kind, ProbeStatus, Space, Volume};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod storage;
#[cfg(test)]
mod tests;
pub use storage::{Preferences, SidebarStore};

/// Reject control characters and Unicode bidi controls before shaping a volume name.
pub fn drive_label(label: &str) -> Option<&str> {
    if label.len() > 128
        || label.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
        })
    {
        return None;
    }
    let label = label.trim();
    (!label.is_empty()).then_some(label)
}

/// Only a canonical drive root may become a Windows sidebar destination. In particular a
/// cached letter is not permission to probe a path, use a UNC target, or trust an identity.
fn display_rows(rows: Vec<Volume>) -> Vec<Volume> {
    let mut out = Vec::new();
    let mut seen = 0u32;
    for mut row in rows {
        let Some(letter) = row.letter.filter(char::is_ascii_uppercase) else {
            continue;
        };
        let bit = 1 << (letter as u8 - b'A');
        if seen & bit != 0 || row.root.to_str() != Some(format!("{letter}:\\").as_str()) {
            continue;
        }
        seen |= bit;
        row.label = row
            .label
            .as_deref()
            .and_then(drive_label)
            .map(str::to_owned);
        row.space = row.space.filter(|s| s.total != 0 && s.available <= s.total);
        row.guid = None;
        row.file_system = None;
        row.remote_target = None;
        row.identity_confirmed = false;
        row.status = ProbeStatus::Cached;
        out.push(row);
    }
    out.sort_by_key(|v| v.letter);
    out
}

/// Optional first-frame input from the application's local cache directory. F4 caps the
/// actual read at 256 KiB + 1 and rejects unknown versions. Never use a settings path here.
pub fn cached_drives(path: &Path) -> Vec<Volume> {
    display_rows(volumes::read_cache(path).unwrap_or_default())
}

// A cache write can itself cause a free-space notification. Ignore sub-MiB drift
// relative to the last save, but always save changes of medium, label or capacity.
fn needs_save(saved: &[Volume], current: &[Volume]) -> bool {
    saved.len() != current.len()
        || saved.iter().zip(current).any(|(a, b)| {
            a.letter != b.letter
                || a.kind != b.kind
                || a.label != b.label
                || match (a.space, b.space) {
                    (Some(old), Some(new)) => {
                        old.total != new.total
                            || old.available.abs_diff(new.available) >= 1024 * 1024
                    }
                    _ => a.space != b.space,
                }
        })
}

#[derive(Default)]
struct Inbox {
    latest: Mutex<Option<DriveUpdate>>,
    stop: AtomicBool,
}

pub struct DriveUpdate {
    pub rows: Vec<Volume>,
    arrivals: u32,
    changed_roots: u32,
}

impl DriveUpdate {
    pub fn topology_changed(&self) -> bool {
        self.changed_roots != 0
    }

    /// A specific mapping appeared, not proof that its server is reachable.
    pub fn arrived(&self, letter: char) -> bool {
        letter.is_ascii_uppercase()
            && self.arrivals & bit(letter) != 0
            && self
                .rows
                .iter()
                .any(|v| v.letter == Some(letter) && v.is_remote())
    }
}

/// An absent or not-yet-enumerated Windows drive could be a disconnected mapping.
/// Reserve its letter's remote budget until *live* discovery identifies local media.
/// Never trust a disk cache as evidence of locality or a UNC target.
#[derive(Default)]
pub struct DriveMap {
    table: Mutex<Option<MappedDriveTable>>,
}

impl DriveClassifier for DriveMap {
    fn classify_drive(&self, letter: char) -> DriveRemote {
        self.table.lock().unwrap().as_ref().map_or(
            if cfg!(windows) {
                DriveRemote::RemoteUnknownServer
            } else {
                DriveRemote::Local
            },
            |t| t.classify_drive(letter),
        )
    }
}

impl DriveMap {
    pub fn install(&self, update: &DriveUpdate) {
        let table = MappedDriveTable::new();
        for letter in 'A'..='Z' {
            let Some(drive) = update.rows.iter().find(|v| v.letter == Some(letter)) else {
                table.set_remote_unknown(letter);
                continue;
            };
            if drive.is_remote() {
                if !(drive.identity_confirmed
                    && drive
                        .remote_target
                        .as_deref()
                        .is_some_and(|unc| table.set_mapped_unc_path(letter, unc)))
                {
                    table.set_remote_unknown(letter);
                }
            } else if drive.kind == Kind::Unknown {
                table.set_remote_unknown(letter);
            }
        }
        *self.table.lock().unwrap() = Some(table);
    }
}

pub struct DriveFeed {
    inbox: Arc<Inbox>,
    signal: SyncSender<()>,
}

impl DriveFeed {
    /// Start once, after the first frame. `None` disables disk writes, including in tests.
    pub fn start(
        cached: Vec<Volume>,
        cache_path: Option<PathBuf>,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let inbox = Arc::new(Inbox::default());
        let shared = inbox.clone();
        let (signal, rx) = mpsc::sync_channel(1);
        let tx = signal.clone();
        thread::Builder::new()
            .name("mdfile-drives".into())
            .spawn(move || {
                run(
                    &shared,
                    display_rows(cached),
                    cache_path.as_deref(),
                    wake,
                    tx,
                    rx,
                );
            })?;
        Ok(Self { inbox, signal })
    }

    pub fn take(&self) -> Option<DriveUpdate> {
        self.inbox.latest.lock().unwrap().take()
    }
}

impl Drop for DriveFeed {
    fn drop(&mut self) {
        self.inbox.stop.store(true, Ordering::Release);
        let _ = self.signal.try_send(());
    }
}

// F4 timeouts detach waiters before the OS thread exits. Only normal navigation
// through NetServices may spend a server permit, even on an explicit sidebar click.
fn targets(rows: &[Volume]) -> Vec<Volume> {
    rows.iter()
        .filter(|v| !v.is_remote() && v.kind != Kind::Unknown)
        .map(|v| Volume::fast(v.root.clone(), v.kind))
        .collect()
}

#[derive(Default)]
struct Snapshot {
    rows: Vec<Volume>,
    // Survives enumeration failure without mutating the last good display.
    invalid: u32,
    changed_roots: u32,
    arrivals: u32,
    failures: u32,
    probe_retries: usize,
}

fn bit(letter: char) -> u32 {
    1 << (letter as u8 - b'A')
}

impl Snapshot {
    fn invalidate(&mut self, events: &[VolumeEvent]) -> bool {
        let mut topology = false;
        for event in events {
            if let VolumeEvent::Removed { root, .. } | VolumeEvent::Arrived { root, .. } = event {
                topology = true;
                if let Some(letter) = root.as_deref().and_then(volumes::drive_letter_of) {
                    self.invalid |= bit(letter);
                    self.arrivals &= !bit(letter);
                    if matches!(event, VolumeEvent::Arrived { network: true, .. }) {
                        self.arrivals |= bit(letter);
                    }
                } else {
                    // A share notification may give a UNC path instead of a letter.
                    // Keep unrelated confirmed mappings; discard ambiguous ones.
                    for v in &self.rows {
                        let affected = match (root, v.remote_target.as_deref()) {
                            (None, _) => true,
                            (Some(path), Some(target)) if v.identity_confirmed => {
                                let share = path.to_string_lossy();
                                let share = share.trim_end_matches('\\');
                                let target = target.trim_end_matches('\\');
                                target.eq_ignore_ascii_case(share)
                                    || target
                                        .get(..share.len())
                                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(share))
                                        && target.as_bytes().get(share.len()) == Some(&b'\\')
                            }
                            _ => v.is_remote(),
                        };
                        if affected && let Some(c) = v.letter {
                            self.invalid |= bit(c);
                            self.arrivals &= !bit(c);
                        }
                    }
                }
            }
        }
        topology
    }

    fn enumerate(&mut self, mut live: Vec<Volume>) -> Result<Vec<Volume>, Duration> {
        live.retain(|v| v.letter.is_some_and(|c| c.is_ascii_uppercase()));
        if live.is_empty() {
            // Windows cannot lose every drive. GetLogicalDrives returns zero on error.
            self.failures = (self.failures + 1).min(8);
            return Err(
                Duration::from_millis(250 << (self.failures - 1)).min(Duration::from_secs(30))
            );
        }
        for fresh in &mut live {
            if self.invalid & bit(fresh.letter.unwrap()) != 0 {
                continue;
            }
            if let Some(old) = self
                .rows
                .iter()
                .find(|v| v.root == fresh.root && v.kind == fresh.kind)
            {
                // Enumeration only discovers roots and kinds. In particular it does not
                // downgrade a confirmed mapping or clear a live offline status.
                *fresh = old.clone();
            }
        }
        self.changed_roots |= std::mem::take(&mut self.invalid);
        self.failures = 0;
        self.rows = live;
        Ok(targets(&self.rows))
    }

    /// Retry even with a quiet watcher. Each retry re-enumerates before starting, so
    /// the launch budget is independent of successful drive discovery. After the last
    /// retry, wait for an external refresh before beginning another series.
    fn start_probe<T>(
        &mut self,
        batch: Vec<Volume>,
        start: impl FnOnce(Vec<Volume>) -> io::Result<T>,
    ) -> (Option<T>, Option<Duration>) {
        const RETRY_MS: [u64; 3] = [250, 500, 1000];
        if batch.is_empty() {
            return (None, None);
        }
        match start(batch) {
            Ok(probe) => {
                self.probe_retries = 0;
                (Some(probe), None)
            }
            Err(_) => {
                let delay = RETRY_MS.get(self.probe_retries).copied();
                self.probe_retries = if delay.is_some() {
                    self.probe_retries + 1
                } else {
                    0
                };
                (None, delay.map(Duration::from_millis))
            }
        }
    }

    fn drain(
        &mut self,
        mut take: impl FnMut() -> Vec<Volume>,
        running: impl FnOnce() -> bool,
    ) -> (bool, bool) {
        // take() rearms the coalesced wake. If the last result arrived after that
        // drain, consume it before dropping the batch, even without another wake.
        let mut results = take();
        let done = !running();
        if done {
            results.extend(take());
        }
        let mut changed = false;
        for mut result in results {
            if let Some(row) = self.rows.iter_mut().find(|v| v.root == result.root) {
                result.label = result
                    .label
                    .as_deref()
                    .and_then(drive_label)
                    .map(str::to_owned);
                *row = result;
                changed = true;
            }
        }
        (changed, done)
    }

    fn save(&self, saved: &mut Vec<Volume>, write: impl FnOnce(&[Volume]) -> io::Result<()>) {
        if self.failures != 0 {
            return;
        }
        let current = display_rows(self.rows.clone());
        if needs_save(saved, &current) && write(&current).is_ok() {
            *saved = current;
        }
    }

    fn publish(&mut self, inbox: &Inbox) {
        let rows = self.rows.clone();
        let mut slot = inbox.latest.lock().unwrap();
        let changed = std::mem::take(&mut self.changed_roots);
        let previous = slot.as_ref().map_or(0, |update| update.arrivals & !changed);
        let changed_roots = changed | slot.as_ref().map_or(0, |update| update.changed_roots);
        let remote = rows
            .iter()
            .filter(|v| v.is_remote())
            .filter_map(|v| v.letter)
            .fold(0, |mask, c| mask | bit(c));
        *slot = Some(DriveUpdate {
            rows,
            changed_roots,
            arrivals: remote & (previous | std::mem::take(&mut self.arrivals)),
        });
    }
}

fn run(
    inbox: &Inbox,
    rows: Vec<Volume>,
    path: Option<&Path>,
    wake: impl Fn(),
    tx: SyncSender<()>,
    rx: mpsc::Receiver<()>,
) {
    let notify_worker = || {
        let tx = tx.clone();
        move || {
            let _ = tx.try_send(());
        }
    };
    let mut watcher = VolumeWatcher::start(notify_worker()).ok();
    let mut probe: Option<VolumeProbe> = None;
    let mut saved = rows.clone();
    let mut snapshot = Snapshot {
        rows,
        ..Snapshot::default()
    };
    let mut refresh = true;
    let mut next_refresh = Instant::now();
    while !inbox.stop.load(Ordering::Acquire) {
        let events = watcher.as_ref().map(|w| w.take()).unwrap_or_default();
        if events
            .iter()
            .any(|e| matches!(e, VolumeEvent::WatcherFailed))
        {
            watcher = None;
        }
        refresh |= !events.is_empty();
        let mut changed = false;
        let now = Instant::now();
        let topology = snapshot.invalidate(&events);
        if (topology && snapshot.failures == 0)
            || (refresh && now >= next_refresh && probe.is_none())
        {
            // Discard the old generation before comparing letters: a replacement USB stick
            // can have exactly the same root and kind. No old completion may reach it.
            probe = None;
            match snapshot.enumerate(volumes::enumerate_fast()) {
                Ok(batch) => {
                    let (started, retry) = snapshot
                        .start_probe(batch, |rows| VolumeProbe::start(rows, notify_worker()));
                    probe = started;
                    refresh = retry.is_some();
                    changed = true;
                    next_refresh = now + retry.unwrap_or(Duration::from_millis(300));
                }
                Err(delay) => {
                    refresh = true;
                    next_refresh = now + delay;
                }
            }
        }
        if let Some(batch) = &probe {
            let (updated, done) = snapshot.drain(|| batch.take(), || batch.running());
            changed |= updated;
            if done {
                probe = None;
            }
        }
        if changed {
            snapshot.publish(inbox);
            wake();
        }
        if probe.is_none()
            && let Some(path) = path
        {
            snapshot.save(&mut saved, |rows| volumes::write_cache(path, rows));
        }
        if refresh && probe.is_none() {
            let _ = rx.recv_timeout(next_refresh.saturating_duration_since(Instant::now()));
        } else if watcher.is_none() {
            if rx.recv_timeout(Duration::from_secs(30)).is_err() {
                refresh = true;
                watcher = VolumeWatcher::start(notify_worker()).ok();
            }
        } else {
            let _ = rx.recv();
        }
    }
}
