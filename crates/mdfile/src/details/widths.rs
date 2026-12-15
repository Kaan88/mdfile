//! Widths only, separate from task 13 session state. A flexible Name and a
//! manually fixed Name of the same intrinsic width must round-trip differently.
use super::Skin;
use mdshared_app::settings;
use mdshared_ui::table::{Align, Column, Table};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};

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
    closed: Option<Receiver<bool>>,
}

impl Widths {
    pub fn start(&mut self, path: PathBuf, wake: impl FnOnce() + Send + 'static) {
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
                    let _ = ack.send(false);
                    return;
                }
            }
            let mut ok = true;
            for () in changes {
                let Some(edits) = latest.lock().unwrap().take() else {
                    continue;
                };
                let text = edits.merge(original);
                ok = match settings::write_atomic(&path, &text) {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("mdfile: column widths: {e}");
                        false
                    }
                }
            }
            let _ = ack.send(ok);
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

    pub fn close(&mut self) -> bool {
        self.save = None;
        self.closed
            .take()
            .is_none_or(|ack| matches!(ack.recv_timeout(Duration::from_millis(300)), Ok(true)))
    }
}
