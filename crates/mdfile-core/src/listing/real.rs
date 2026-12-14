//! Thin real adapters over `mdshared_app::dirlist::FolderRead` and
//! `mdshared_app::dirwatch::DirWatcher`.

use super::{
    FolderReader, FolderWatcher, ReadHandle, ReaderEvent, ReaderId, WatchHandle, WatchOptions,
};
use crate::location::FolderPath;
use mdshared_app::dirlist::{BatchOptions, Entry, FolderRead, ReadEvent};
use mdshared_app::dirwatch::{DirWatcher, Signal};
use std::io;
use std::sync::Arc;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// Production [`FolderReader`] backed by [`FolderRead::start_streaming`].
#[derive(Clone)]
pub struct RealFolderReader {
    wake: WakeFn,
}

impl RealFolderReader {
    /// Creates a reader that invokes `wake` whenever new stream events or completion arrive.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            wake: Arc::new(wake),
        }
    }
}

impl FolderReader for RealFolderReader {
    type Read = RealReadHandle;

    fn start_read(&mut self, path: &FolderPath, options: BatchOptions) -> io::Result<Self::Read> {
        let wake = Arc::clone(&self.wake);
        let read = FolderRead::start_streaming(path.to_path_buf(), options, move || wake())?;
        Ok(RealReadHandle { read })
    }
}

/// Active streaming [`FolderRead`] handle.
pub struct RealReadHandle {
    read: FolderRead,
}

impl ReadHandle for RealReadHandle {
    fn id(&self) -> ReaderId {
        self.read.id().into()
    }

    fn take_events(&mut self) -> Vec<ReaderEvent> {
        self.read
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                ReadEvent::Batch { id, entries } => Some(ReaderEvent::Batch {
                    id: id.into(),
                    entries,
                }),
                ReadEvent::Error { id, error } => Some(ReaderEvent::Error {
                    id: id.into(),
                    error,
                }),
                ReadEvent::Complete { id, total } => Some(ReaderEvent::Complete {
                    id: id.into(),
                    total,
                }),
                _ => None,
            })
            .collect()
    }

    fn take_checked(&mut self) -> Option<io::Result<Vec<Entry>>> {
        self.read.take_checked().map(|(_, result)| result)
    }

    fn cancel(&mut self) {
        self.read.cancel();
    }
}

/// Production [`FolderWatcher`] backed by [`DirWatcher::builder`].
#[derive(Clone)]
pub struct RealFolderWatcher {
    wake: WakeFn,
}

impl RealFolderWatcher {
    /// Creates a watcher factory that invokes `wake` when settled changes arrive.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            wake: Arc::new(wake),
        }
    }
}

impl FolderWatcher for RealFolderWatcher {
    type Watch = RealWatchHandle;

    fn start_watch(&mut self, path: &FolderPath, options: WatchOptions) -> io::Result<Self::Watch> {
        let mut builder = DirWatcher::builder(path.to_path_buf());
        if options.periodic_reconcile {
            if let Some(entries) = options.initial_entries {
                builder = builder.initial_entries(entries);
            }
        } else {
            builder = builder.reconcile_interval(None);
        }
        let wake = Arc::clone(&self.wake);
        let watcher = builder.start(move || wake())?;
        Ok(RealWatchHandle { watcher })
    }
}

/// Active [`DirWatcher`] handle.
pub struct RealWatchHandle {
    watcher: DirWatcher,
}

impl WatchHandle for RealWatchHandle {
    fn take_with_snapshot(&mut self) -> (Vec<Signal>, Option<Vec<Entry>>) {
        // Acknowledge before taking per DirWatcher's wake contract.
        self.watcher.woken();
        self.watcher.take_with_snapshot()
    }
}
