//! Worker-only thumbnail input. See docs/M2-THUMB-READER.md for what the
//! identity and placeholder checks do and do not cover.

use std::{io, path::Path, time::SystemTime};

#[cfg(any(windows, test))]
mod guard;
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

/// One listed file, exactly as the scan reported it.
#[derive(Clone, Copy, Debug)]
pub struct Listed<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// No later than the start of the scan. A file changed or renamed after
    /// this is refused, whatever its size and dates say.
    pub scanned: SystemTime,
}

/// The file that the bytes came from. `change` moves on every write, rename
/// and attribute or time change, including one that restores the other dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume: u64,
    pub id: [u8; 16],
    pub change: i64,
}

/// Read a nonempty local file that is still the one the scan listed. Cloud
/// placeholders are exposed to this thread for the call, or nothing is opened.
/// Cancellation is cooperative between synchronous calls; never use on the UI thread.
pub fn read_listed(
    file: &Listed<'_>,
    max_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> io::Result<(Vec<u8>, FileIdentity)> {
    #[cfg(windows)]
    {
        windows::exposed(|| windows::read(file, max_bytes, cancelled))
    }
    #[cfg(not(windows))]
    {
        let _ = (file, max_bytes, cancelled);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Is the file under this name still the one that was read, unchanged? Asks
/// the folder only and never opens the file. Same rules as [`read_listed`].
pub fn recheck(
    file: &Listed<'_>,
    was: &FileIdentity,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::exposed(|| windows::recheck(file, was, cancelled))
    }
    #[cfg(not(windows))]
    {
        let _ = (file, was, cancelled);
        Err(io::ErrorKind::Unsupported.into())
    }
}
