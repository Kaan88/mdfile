use crate::PIPE;
use crate::win::{Handle, check, invalid, wide};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

pub const REQUEST: usize = 512;
pub const RESPONSE: usize = 48 * 1024;
const CLIENT_ACCESS: u32 = 0x0010_0183; // Synchronize, read/write data, read/write attributes, no FILE_CREATE_PIPE_INSTANCE.
const POLL: Duration = Duration::from_millis(10);

struct Local(*mut core::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: pointer was allocated by a Win32 conversion API using LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

pub fn valid_sid(sid: &str) -> bool {
    sid.len() <= 192
        && sid.strip_prefix("S-1-").is_some_and(|tail| {
            tail.split('-').count() >= 2
                && tail
                    .split('-')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

pub fn server(owner: &str) -> io::Result<Handle> {
    if !valid_sid(owner) {
        return Err(invalid("invalid owner SID"));
    }
    let sddl = wide(format!(
        "O:SYG:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{CLIENT_ACCESS:#x};;;{owner})S:(ML;;NW;;;ME)"
    ));
    let mut sd = null_mut();
    // SAFETY: valid SDDL string and mutable descriptor pointer.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    })?;
    let descriptor = Local(sd);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: descriptor is valid for this call; the handle is synchronous and local-only.
    Handle::new(unsafe {
        CreateNamedPipeW(
            wide(PIPE).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 * 1024,
            4096,
            0,
            &attrs,
        )
    })
}

pub fn accept(pipe: &Handle) -> io::Result<bool> {
    // SAFETY: synchronous server handle in nonblocking mode.
    if unsafe { ConnectNamedPipe(pipe.0, null_mut()) } != 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|e| e as u32) {
        Some(ERROR_PIPE_CONNECTED) => Ok(true),
        Some(ERROR_PIPE_LISTENING) => Ok(false),
        Some(ERROR_NO_DATA) => {
            disconnect(pipe);
            Ok(false)
        }
        _ => Err(error),
    }
}

pub fn disconnect(pipe: &Handle) {
    // SAFETY: server pipe instance. An already-closed peer is expected.
    unsafe { DisconnectNamedPipe(pipe.0) };
}

pub fn open_client() -> io::Result<Handle> {
    Handle::open(
        PIPE,
        CLIENT_ACCESS,
        SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
    )
}

pub fn check_peer(pipe: &Handle, expected_pid: u32) -> io::Result<()> {
    let mut pid = 0;
    // SAFETY: valid pipe handle and output pointer.
    check(unsafe { GetNamedPipeServerProcessId(pipe.0, &mut pid) })?;
    if pid != expected_pid || pid == 0 {
        return Err(invalid("pipe server PID does not match SCM"));
    }
    let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
    // SAFETY: setting current pipe mode, no remote collection options.
    check(unsafe { SetNamedPipeHandleState(pipe.0, &mode, null(), null()) })
}

pub fn read(pipe: &Handle, bytes: &mut [u8], timeout: Duration) -> io::Result<usize> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut got = 0;
        // SAFETY: live synchronous handle and bounded output buffer.
        if unsafe {
            ReadFile(
                pipe.0,
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                &mut got,
                null_mut(),
            )
        } != 0
        {
            return Ok(got as usize);
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_NO_DATA as i32) {
            return Err(e);
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        sleep(POLL);
    }
}

pub fn write(pipe: &Handle, bytes: &[u8], timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut sent = 0;
        // SAFETY: message buffer and live synchronous handle.
        check(unsafe {
            WriteFile(
                pipe.0,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut sent,
                null_mut(),
            )
        })?;
        if sent as usize == bytes.len() {
            return Ok(());
        }
        if sent != 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        sleep(POLL);
    }
}

pub fn is_installer(pipe: &Handle, owner: &str) -> io::Result<bool> {
    // SAFETY: compare the account from the connected client's last message, under an
    // identification token. Revert before executing any command in the service context.
    check(unsafe { ImpersonateNamedPipeClient(pipe.0) })?;
    let result = (|| {
        let mut token = null_mut();
        check(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) })?;
        let token = Handle::new(token)?;
        let mut bytes = 0;
        unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut bytes) };
        if bytes == 0 || bytes > 4096 {
            return Err(invalid("invalid TOKEN_USER size"));
        }
        let mut aligned = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        check(unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                aligned.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            )
        })?;
        let user = unsafe { &*aligned.as_ptr().cast::<TOKEN_USER>() };
        let mut sid = null_mut();
        check(unsafe { ConvertStringSidToSidW(wide(owner).as_ptr(), &mut sid) })?;
        let expected = Local(sid);
        Ok(unsafe { EqualSid(user.User.Sid, expected.0) } != 0)
    })();
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    result
}
