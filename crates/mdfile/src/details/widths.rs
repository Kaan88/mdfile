//! Widths only, separate from task 13 session state. A flexible Name and a
//! manually fixed Name of the same intrinsic width must round-trip differently.
use super::Skin;
use mdshared_app::settings;
use mdshared_ui::table::{Align, Column, Table};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};

/// Every table starts from here, so a reset keeps how the first one resizes.
pub(super) fn table(skin: Skin) -> Table {
    Table::new(columns(skin)).with_deferred_resize(false)
}

pub(super) fn columns(s: Skin) -> Vec<Column> {
    ["Name", "Date modified", "Type", "Size"]
        .into_iter()
        .enumerate()
        .map(|(k, title)| {
            let col = Column::new(k as u32, title, s.column_widths[k]).min(s.column_min[k]);
            match k {
                0 => col.flex(1.),
                2 => col.unsortable(),
                3 => col.align(Align::Right),
                _ => col,
            }
        })
        .collect()
}

type Saved = [Option<f32>; 4];
const CLOSE_WAIT: Duration = Duration::from_millis(300);

#[derive(Debug)]
pub(super) enum CloseError {
    Read(io::Error),
    Write(io::Error),
    Timeout,
    Disconnected,
}

impl std::error::Error for CloseError {}

impl std::fmt::Display for CloseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => write!(f, "read failed, saving disabled: {e}"),
            Self::Write(e) => write!(f, "final write failed: {e}"),
            Self::Timeout => write!(f, "worker did not confirm within {CLOSE_WAIT:?}"),
            Self::Disconnected => f.write_str("worker disconnected without confirmation"),
        }
    }
}

// A save can arrive before the UI has even received the initial read. Keep
// cumulative edits so coalescing never drops an earlier column or reset.
#[derive(Default, Clone, Copy)]
struct Edits {
    touched: [bool; 4],
    widths: Saved,
}

impl Edits {
    fn merge(self, original: Saved) -> String {
        let mut writer = settings::Writer::new("details");
        for (k, saved) in original.into_iter().enumerate() {
            let width = if self.touched[k] {
                self.widths[k]
            } else {
                saved.or(self.widths[k])
            };
            if let Some(w) = width {
                writer.line(&k.to_string(), &w.to_string());
            }
        }
        writer.finish()
    }
}

#[derive(Default)]
pub(super) struct Widths {
    load: Option<Receiver<Saved>>,
    edits: Edits,
    save: Option<SyncSender<()>>,
    latest: Arc<Mutex<Option<Edits>>>,
    closed: Option<Receiver<Result<(), CloseError>>>,
}

impl Widths {
    #[cfg(feature = "measure-m1")]
    pub(super) fn started(&self) -> bool {
        self.closed.is_some()
    }

    pub fn start(&mut self, path: PathBuf, wake: impl FnOnce() + Send + 'static) {
        self.start_with_writer(path, wake, settings::write_atomic);
    }

    fn start_with_writer(
        &mut self,
        path: PathBuf,
        wake: impl FnOnce() + Send + 'static,
        write: impl Fn(&Path, &str) -> io::Result<()> + Send + 'static,
    ) {
        let (ready, load) = mpsc::sync_channel(1);
        let (save, changes) = mpsc::sync_channel(1);
        let (ack, closed) = mpsc::sync_channel(1);
        self.closed = Some(closed);
        let latest = self.latest.clone();
        self.load = Some(load);
        self.save = Some(save);
        std::thread::spawn(move || {
            let mut original = [None; 4];
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    let min = Skin::look_a().column_min;
                    for (key, value) in settings::pairs(&text) {
                        if let Ok(k) = key.parse::<usize>()
                            && k < original.len()
                            && let Ok(width) = value.parse::<f32>()
                            && (min[k]..=16384.).contains(&width)
                        {
                            original[k] = Some(width);
                        }
                    }
                    let _ = ready.send(original);
                    wake();
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    eprintln!("mdfile: cannot read column widths; saving disabled: {e}");
                    let _ = ack.send(Err(CloseError::Read(e)));
                    return;
                }
            }
            let mut result = Ok(());
            for () in changes {
                let Some(edits) = latest.lock().unwrap().take() else {
                    continue;
                };
                let text = edits.merge(original);
                result = write(&path, &text).map_err(|e| {
                    eprintln!("mdfile: column widths: {e}");
                    CloseError::Write(e)
                });
            }
            let _ = ack.send(result);
        });
    }

    pub fn apply(&mut self, table: &mut Table) -> bool {
        let mut changed = false;
        if let Some(saved) = self.load.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.load = None;
            for (k, width) in saved.into_iter().enumerate() {
                if !self.edits.touched[k]
                    && let Some(w) = width
                {
                    let column = &table.columns()[k];
                    changed |= column.width != w || column.flex != 0.;
                    table.set_width(k, w);
                }
            }
        }
        changed
    }

    pub fn save(&mut self, table: &Table, k: usize) {
        self.edits.touched[k] = true;
        for (slot, c) in self.edits.widths.iter_mut().zip(table.columns()) {
            *slot = (c.flex == 0.).then_some(c.width);
        }
        if let Some(save) = &self.save {
            *self.latest.lock().unwrap() = Some(self.edits);
            if let Err(mpsc::TrySendError::Disconnected(_)) = save.try_send(()) {
                self.save = None;
            }
        }
    }

    fn stop(&mut self) -> Option<Receiver<Result<(), CloseError>>> {
        self.save = None;
        self.closed.take()
    }

    pub fn close(&mut self) -> Result<(), CloseError> {
        let Some(ack) = self.stop() else {
            return Ok(());
        };
        ack.recv_timeout(CLOSE_WAIT).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => CloseError::Timeout,
            mpsc::RecvTimeoutError::Disconnected => CloseError::Disconnected,
        })?
    }

    /// Persistence tests need the worker's actual result, not the UI exit policy.
    #[cfg(test)]
    pub(super) fn drain(&mut self) -> Result<(), CloseError> {
        self.stop()
            .expect("widths worker not started")
            .recv_timeout(Duration::from_secs(30))
            .expect("widths worker disconnected or exceeded the 30 s test watchdog")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::details::{Details, tests::Fixture};

    #[test]
    fn bounded_close_distinguishes_blocked_writer_from_write_error() {
        let root = Fixture::new("blocked-widths");
        let path = root.0.join("widths.ini");
        let mut d = Details::new(Skin::look_a());
        let (entered, started) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let watchdog = Duration::from_secs(5);
        d.widths.start_with_writer(
            path.clone(),
            || {},
            move |_, _| {
                entered.send(()).unwrap();
                blocked.recv_timeout(watchdog).unwrap();
                finished.send(()).unwrap();
                Ok(())
            },
        );
        d.widths.save(&d.table, 0);
        started.recv_timeout(watchdog).unwrap();
        let start = std::time::Instant::now();
        let timeout = d.widths.close();
        let elapsed = start.elapsed();
        release.send(()).unwrap();
        done.recv_timeout(watchdog).unwrap();
        assert!(matches!(timeout, Err(CloseError::Timeout)), "{timeout:?}");
        assert_eq!(CLOSE_WAIT, Duration::from_millis(300));
        assert!(elapsed >= CLOSE_WAIT && elapsed < watchdog, "{elapsed:?}");

        let mut failing = Widths::default();
        failing.start_with_writer(
            path,
            || {},
            |_, _| Err(std::io::ErrorKind::PermissionDenied.into()),
        );
        failing.save(&d.table, 0);
        let error = failing.drain().unwrap_err();
        assert!(
            matches!(error, CloseError::Write(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
    }
}
