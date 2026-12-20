//! A run log owned by the spike, independent of the runner's lifetime.

use std::backtrace::Backtrace;
use std::fmt::Arguments;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::w;

static LOG: OnceLock<File> = OnceLock::new();

pub fn start() -> io::Result<()> {
    let (temp, _handle) = crate::files::open_temp()?;
    let name = std::env::var_os("MDFILE_S3_RUN_LOG");
    let mut options = OpenOptions::new();
    options
        .append(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let (path, runner) = match name {
        Some(name) => {
            let name = name
                .to_str()
                .ok_or_else(|| io::Error::other("invalid runner log name"))?;
            if !name.starts_with("s3-owner-")
                || !name.ends_with(".log")
                || Path::new(name).file_name().and_then(|f| f.to_str()) != Some(name)
            {
                return Err(io::Error::other("invalid runner log name"));
            }
            (temp.join(name), true)
        }
        None => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?;
            options.create_new(true);
            (
                temp.join(format!(
                    "s3-spike-{}-{}.log",
                    std::process::id(),
                    now.as_nanos()
                )),
                false,
            )
        }
    };
    let file = options.open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other("run log must be a regular file"));
    }
    let handle = file.as_raw_handle();
    LOG.set(file)
        .map_err(|_| io::Error::other("run log already initialized"))?;
    panic::set_hook(Box::new(|info| {
        line(format_args!(
            "S3 panic on {:?}: {info}\nBacktrace:\n{}",
            std::thread::current().name(),
            Backtrace::force_capture()
        ));
        if let Some(log) = LOG.get() {
            let _ = log.sync_data();
        }
    }));
    if !runner {
        let _ = writeln!(io::stderr().lock(), "S3 spike log: {}", path.display());
    }
    // SAFETY: LOG owns this append handle for the rest of the process. This also routes
    // toolkit stderr (e.g. queued redraw traces) to the run log, even on a direct launch.
    unsafe { SetStdHandle(STD_ERROR_HANDLE, HANDLE(handle)) }.map_err(io::Error::other)?;
    line(format_args!("S3 spike log: {}", path.display()));
    Ok(())
}

/// Logging must not panic on a disconnected or otherwise unwritable terminal.
pub fn line(args: Arguments<'_>) {
    let text = format!("{args}\n");
    if let Some(log) = LOG.get() {
        let mut writer = log;
        let _ = writer.write_all(text.as_bytes());
    } else {
        let _ = io::stderr().lock().write_all(text.as_bytes());
    }
}

/// Run a callback without unwinding through its foreign caller. The panic hook records the
/// original panic and backtrace. Keep the payload out of foreign frames even if Drop panics.
pub fn catch<T>(name: &str, f: impl FnOnce() -> T) -> Option<T> {
    match panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => Some(value),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("<non-string panic payload>");
            line(format_args!("S3 caught panic in {name}: {message}"));
            std::mem::forget(payload);
            None
        }
    }
}

/// Also guards direct launches and a spike left running after its runner goes away.
pub struct Instance(OwnedHandle);

impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        // SAFETY: no custom attributes. The returned handle is transferred once to OwnedHandle.
        let raw = unsafe { CreateMutexW(None, false, w!("Local\\mdfile-s3-spike")) }
            .map_err(io::Error::other)?;
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        // SAFETY: this is a live mutex handle and the wait is non-blocking.
        match unsafe { WaitForSingleObject(raw, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self(handle))),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: main releases the mutex on the same thread that acquired it.
        let _ = unsafe { ReleaseMutex(HANDLE(self.0.as_raw_handle())) };
    }
}
