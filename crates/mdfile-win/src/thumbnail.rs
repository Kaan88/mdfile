//! Worker-only thumbnail input. See docs/M2-THUMB-READER.md for the limits
//! of scan identity and filesystem no-recall semantics.

use std::{io, path::Path, time::SystemTime};

#[cfg(windows)]
mod windows;

/// Run the whole job (including decode) in Windows thread background mode.
/// If the worker cannot enter background mode, the job does not run.
pub fn background<R>(job: impl FnOnce() -> R) -> io::Result<R> {
    #[cfg(windows)]
    {
        windows::background(job)
    }
    #[cfg(not(windows))]
    {
        drop(job);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Read a nonempty file with a matching scan stamp. No fallback by path.
/// Cancellation is cooperative between synchronous calls; never use on the UI thread.
pub fn read_local(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    max_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        windows::read(path, size, modified, created, max_bytes, cancelled)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, size, modified, created, max_bytes, cancelled);
        Err(io::ErrorKind::Unsupported.into())
    }
}
