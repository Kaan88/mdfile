//! Win32 `CancelSynchronousIo` integration for cancelling abandoned blocking worker operations
//! (PLAN §3.10, §5.1).
//!
//! All `unsafe` Win32 calls stay inside `mdfile-win`; `mdfile-core` interacts with this module
//! solely through the safe [`SyncIoCanceller`] and [`ThreadIoCancel`] traits.

use mdfile_core::net::{SyncIoCanceller, ThreadIoCancel};

/// Windows [`SyncIoCanceller`] backed by `DuplicateHandle` (`THREAD_TERMINATE`) and
/// `CancelSynchronousIo`.
///
/// On non-Windows platforms this is a no-op returning `None`.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinSyncIoCanceller;

impl SyncIoCanceller for WinSyncIoCanceller {
    fn capture_current_thread(&self) -> Option<Box<dyn ThreadIoCancel>> {
        #[cfg(windows)]
        {
            imp::OwnedThreadHandle::current_thread()
                .ok()
                .map(|handle| Box::new(handle) as Box<dyn ThreadIoCancel>)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

#[cfg(windows)]
mod imp {
    use mdfile_core::net::{CancelIoOutcome, ThreadIoCancel};
    use std::io;
    use windows_sys::Win32::Foundation::{
        CloseHandle, DuplicateHandle, ERROR_NOT_FOUND, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::IO::CancelSynchronousIo;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_TERMINATE,
    };

    /// Owned Win32 thread handle with `THREAD_TERMINATE` access (minimum right required by
    /// `CancelSynchronousIo`), closed once on drop.
    pub(super) struct OwnedThreadHandle(HANDLE);

    // SAFETY: A duplicated real Win32 thread HANDLE is a process-wide kernel handle valid
    // across threads for CancelSynchronousIo and CloseHandle. OwnedThreadHandle has unique
    // ownership and closes the handle exactly once in Drop.
    unsafe impl Send for OwnedThreadHandle {}
    unsafe impl Sync for OwnedThreadHandle {}

    impl OwnedThreadHandle {
        pub(super) fn current_thread() -> io::Result<Self> {
            let mut duplicated: HANDLE = std::ptr::null_mut();
            // SAFETY: GetCurrentProcess() and GetCurrentThread() return valid pseudo-handles;
            // `duplicated` is a valid aligned out-pointer. THREAD_TERMINATE is the exact right
            // documented by Microsoft for CancelSynchronousIo.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    GetCurrentThread(),
                    GetCurrentProcess(),
                    &mut duplicated,
                    THREAD_TERMINATE,
                    0,
                    0,
                )
            };
            if ok == 0 || duplicated.is_null() || duplicated == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(duplicated))
        }
    }

    impl ThreadIoCancel for OwnedThreadHandle {
        fn cancel_synchronous_io(&self) -> CancelIoOutcome {
            // SAFETY: `self.0` is a live duplicated thread handle with THREAD_TERMINATE access,
            // protected by CancelSignal's mutex so Drop/CloseHandle cannot run concurrently.
            // CancelSynchronousIo does not wait for the cancelled I/O to complete.
            let ok = unsafe { CancelSynchronousIo(self.0) };
            if ok != 0 {
                CancelIoOutcome::Cancelled
            } else {
                // SAFETY: GetLastError reads the calling thread's last-error slot.
                let code = unsafe { GetLastError() };
                if code == ERROR_NOT_FOUND {
                    CancelIoOutcome::NotPending
                } else {
                    CancelIoOutcome::Failed
                }
            }
        }
    }

    impl Drop for OwnedThreadHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` is uniquely owned by `self` and closed exactly once here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdfile_core::net::{CancelIoOutcome, CancelSignal};

    #[test]
    fn capture_and_cancel_idle_thread_is_safe_and_nonblocking() {
        let canceller = WinSyncIoCanceller;
        let handle = canceller.capture_current_thread();
        #[cfg(windows)]
        {
            let handle = handle.expect("DuplicateHandle on current thread must succeed");
            assert_eq!(handle.cancel_synchronous_io(), CancelIoOutcome::NotPending);
        }
        #[cfg(not(windows))]
        {
            assert!(handle.is_none());
        }
    }

    #[test]
    fn cancel_signal_scope_releases_thread_handle_on_drop() {
        let canceller = WinSyncIoCanceller;
        let signal = CancelSignal::new();

        {
            let _scope = signal
                .enter_scope(&canceller)
                .expect("fresh signal enters scope");
            assert_eq!(signal.cancel(), CancelIoOutcome::NotPending);
            assert!(signal.is_cancelled());
        }

        // Calling cancel again after the scope drops must not touch a closed handle.
        assert_eq!(signal.cancel(), CancelIoOutcome::NotPending);
        // Re-entering a cancelled signal is rejected immediately without capturing a handle.
        assert!(signal.enter_scope(&canceller).is_none());
    }
}
