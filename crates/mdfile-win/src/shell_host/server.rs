//! The helper's own side: check who is asking, then answer one request at a time.

use super::protocol::Message;
use super::recycle::{How, Shell};
use super::{IDLE, recycle};
use crate::ops::WinFs;
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW;
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Not started by a mdfile that listens.
const NOT_ASKED: i32 = 2;
/// The conversation broke off.
const BROKEN: i32 = 3;

/// No request has this number.
const NONE: u64 = u64::MAX;

/// How often the parent hears that Windows is getting on with a batch.
const SAY_EVERY: Duration = Duration::from_secs(1);

/// `PROCESS_BASIC_INFORMATION`, of which only the parent is of interest.
#[repr(C)]
struct ProcessBasics {
    exit_status: isize,
    environment: usize,
    affinity: usize,
    priority: isize,
    process: usize,
    parent: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: i32,
        information: *mut core::ffi::c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

pub(super) fn serve() -> i32 {
    let Some((mut input, output)) = pipes_of_the_parent() else {
        return NOT_ASKED;
    };
    // SAFETY: plain flags, and an empty terminated string, which takes the current folder
    // out of the places that libraries are loaded from.
    unsafe {
        // An extension's trouble is an error, not a message box nobody can see.
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        SetDllDirectoryW([0u16].as_ptr());
    }
    // The apartment of a request must not sit in a blocking read, so another thread reads.
    // It also takes the one message that may come while a request is worked on.
    let (send, requests) = mpsc::channel();
    let stopped = Arc::new(AtomicU64::new(NONE));
    let stop = Arc::clone(&stopped);
    let reader = std::thread::Builder::new()
        .name("mdfile-shell-requests".into())
        .spawn(move || {
            loop {
                let message = Message::read(&mut input);
                if let Ok(Some(Message::Stop { id })) = message {
                    stop.store(u64::from(id), Ordering::Release);
                    continue;
                }
                let last = !matches!(message, Ok(Some(_)));
                if send.send(message).is_err() || last {
                    return;
                }
            }
        });
    let ready = Message::Ready {
        process: std::process::id(),
    };
    // Everything on this thread writes here: the answers, and what comes before them.
    let output = Rc::new(RefCell::new(output));
    let say = |message: &Message| message.write(&mut *output.borrow_mut());
    // It reads the bins, and keeps what their records said from one batch to the next.
    let disk = Rc::new(RefCell::new(WinFs::new()));
    if reader.is_err() || say(&ready).is_err() {
        return BROKEN;
    }
    loop {
        match requests.recv_timeout(IDLE) {
            Ok(Ok(Some(Message::Recycle { id, items }))) => {
                let (to, last) = (Rc::clone(&output), Cell::new(Instant::now()));
                let moving = move || {
                    if last.get().elapsed() >= SAY_EVERY {
                        last.set(Instant::now());
                        // If nobody listens any more, the answer will find that out.
                        let _ = Message::Working { id }.write(&mut *to.borrow_mut());
                    }
                };
                let stopped = Arc::clone(&stopped);
                let shell = Shell {
                    disk: Rc::clone(&disk),
                    moving: Box::new(moving),
                    go_on: Box::new(move || stopped.load(Ordering::Acquire) != u64::from(id)),
                    how: How::Guarded,
                };
                let answers = recycle::recycle(&items, shell);
                if say(&Message::Recycled { id, answers }).is_err() {
                    return BROKEN;
                }
            }
            // The parent closed its end, or has had no use for this process in a while.
            Ok(Ok(None)) | Err(mpsc::RecvTimeoutError::Timeout) => return 0,
            Ok(Ok(Some(_)) | Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => return BROKEN,
        }
    }
}

/// Standard input and output, if both are pipes that this process's parent made. Requests
/// come from nowhere else. They are taken away from the rest of the process: whatever an
/// extension prints must not end up between two messages.
fn pipes_of_the_parent() -> Option<(File, File)> {
    let parent = parent()?;
    let mut ends = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE].map(|which| {
        // SAFETY: plain calls. The handle is this process's own, and once its standard
        // place is empty nobody else uses or closes it.
        unsafe {
            let handle = GetStdHandle(which);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut maker = 0;
            // Anonymous pipes are named ones underneath, and fail this only when the
            // handle is no pipe at all.
            if GetNamedPipeServerProcessId(handle, &mut maker) == 0
                || maker != parent
                || SetStdHandle(which, std::ptr::null_mut()) == 0
            {
                return None;
            }
            Some(File::from_raw_handle(handle.cast()))
        }
    });
    Some((ends[0].take()?, ends[1].take()?))
}

/// The process that started this one.
fn parent() -> Option<u32> {
    // SAFETY: plain integers, for which all zeros are a value; the size is the struct's own.
    unsafe {
        let mut basics: ProcessBasics = std::mem::zeroed();
        let status = NtQueryInformationProcess(
            GetCurrentProcess(),
            0,
            std::ptr::addr_of_mut!(basics).cast(),
            size_of::<ProcessBasics>() as u32,
            std::ptr::null_mut(),
        );
        (status >= 0).then_some(basics.parent as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_has_a_parent_and_it_is_not_itself() {
        let parent = parent().expect("Windows says who started the tests");
        assert_ne!(parent, 0);
        assert_ne!(parent, std::process::id());
    }
}
