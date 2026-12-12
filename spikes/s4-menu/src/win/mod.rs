//! The Win32 part (compiled on Windows only, so NOT compiled or run when this spike was written:
//! every call was checked by hand against the source of the `windows` crate 0.62.2, and the
//! shell calls mirror Sprawl's working `shellmenu.rs`).

pub mod helper;
pub mod mainwin;
pub mod shell;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::protocol::Mem;

/// This process's working set and private bytes.
pub fn mem() -> Mem {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS, c.cb) }.as_bool();
    if !ok {
        return Mem::default();
    }
    Mem {
        working_set: c.WorkingSetSize as u64,
        private: c.PrivateUsage as u64,
    }
}

/// Whether process `pid` is still running (None when Windows will not say).
pub fn process_alive(pid: u32) -> Option<bool> {
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let h = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            // gone (or never ours): ERROR_INVALID_PARAMETER for a pid that no longer exists
            Err(_) => return Some(false),
        };
        let mut code = 0u32;
        let r = GetExitCodeProcess(h, &mut code);
        let _ = CloseHandle(h);
        r.ok().map(|_| code == STILL_ACTIVE)
    }
}
