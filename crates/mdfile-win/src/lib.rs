//! Windows-specific platform glue for mdfile.
//!
//! Every `unsafe` line and COM call of the application lives in this crate (PLAN §5.1).

/// The records Windows keeps beside each item in the Recycle Bin.
pub mod bin_record;
pub mod clipboard;
pub mod io_cancel;

pub mod open;
/// The real-disk operation-engine adapter (M3 task 3). Windows-only: every
/// line of it is Windows API surface.
#[cfg(windows)]
pub mod ops;
pub mod shell_address;
pub mod shell_host;
pub mod thumbnail;

pub use io_cancel::WinSyncIoCanceller;

use std::time::Instant;

/// Convert a UTC file timestamp to the local clock for a visible Details cell.
#[cfg(windows)]
pub fn local_time(time: std::time::SystemTime) -> Option<String> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let epoch = std::time::UNIX_EPOCH - std::time::Duration::from_secs(11_644_473_600);
    let ticks = u64::try_from(time.duration_since(epoch).ok()?.as_nanos() / 100).ok()?;
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain integer fields; both outputs are written before use. Null selects local TZ.
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local = utc;
        if FileTimeToSystemTime(&file, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
        {
            return None;
        }
        Some(format!(
            "{:02}.{:02}.{:04} {:02}:{:02}",
            local.wDay, local.wMonth, local.wYear, local.wHour, local.wMinute
        ))
    }
}

/// Returns the process creation time aligned to [`Instant`], when available on this platform.
///
/// Used as the zero point of [`mdfile_core::trace::StartupTrace`] so first-frame timings include
/// loader and CRT startup before `main`.
#[cfg(windows)]
pub fn process_start() -> Option<Instant> {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid for the current process, and all
    // four FILETIME out-pointers are valid, initialized stack locals.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    let to_u64 = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let created_100ns = to_u64(created);

    for _ in 0..5 {
        let before = Instant::now();
        let mut now = zero;
        // SAFETY: `now` is a valid mutable stack local.
        unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
        let span = before.elapsed();
        if span <= Duration::from_millis(1) {
            let elapsed_100ns = to_u64(now).checked_sub(created_100ns)?;
            let age = Duration::from_nanos(elapsed_100ns.checked_mul(100)?);
            return (before + span / 2).checked_sub(age);
        }
    }
    None
}

/// Non-Windows fallback: returns `None` so callers fall back to `main` entry time.
#[cfg(not(windows))]
pub fn process_start() -> Option<Instant> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_start_is_not_in_the_future() {
        let now = Instant::now();
        if let Some(start) = process_start() {
            assert!(start <= now);
        }
    }
}
