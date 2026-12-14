use crate::SERVICE;
use crate::private_dir::descriptor;
use crate::win::{check, invalid, wide};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE};
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Storage::FileSystem::{DELETE, WRITE_DAC};
use windows_sys::Win32::System::Services::*;

pub struct Service(SC_HANDLE);

impl Service {
    pub fn register(image_path: &str, owner: &str) -> io::Result<()> {
        let dacl = descriptor(&format!(
            "D:P(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;LCRP;;;{owner})"
        ))?;
        // SAFETY: local service manager and valid NUL-terminated strings.
        let scm = Self::owned(unsafe {
            OpenSCManagerW(
                null(),
                null(),
                SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
            )
        })?;
        let service = Self::owned(unsafe {
            CreateServiceW(
                scm.0,
                wide(SERVICE).as_ptr(),
                wide("mdfile S5 NTFS spike").as_ptr(),
                DELETE | WRITE_DAC | SERVICE_CHANGE_CONFIG,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                wide(image_path).as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
            )
        })?;
        let result = (|| {
            let mut required = wide(
                "SeChangeNotifyPrivilege\0SeImpersonatePrivilege\0SeBackupPrivilege\0SeManageVolumePrivilege\0",
            );
            let info = SERVICE_REQUIRED_PRIVILEGES_INFOW {
                pmszRequiredPrivileges: required.as_mut_ptr(),
            };
            // SAFETY: double-NUL privilege MULTI_SZ and a live descriptor with a DACL.
            check(unsafe {
                ChangeServiceConfig2W(
                    service.0,
                    SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
                    (&info as *const SERVICE_REQUIRED_PRIVILEGES_INFOW).cast(),
                )
            })?;
            check(unsafe { SetServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, dacl.0) })
        })();
        if let Err(original) = result {
            if let Err(rollback) = service.delete() {
                return Err(io::Error::other(format!(
                    "SCM configuration failed ({original}); registration rollback failed ({rollback})"
                )));
            }
            return Err(original);
        }
        Ok(())
    }

    pub fn open(access: u32) -> io::Result<Self> {
        // SAFETY: default local SCM and active database; returned handles are owned.
        let scm = Self::owned(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })?;
        Self::owned(unsafe { OpenServiceW(scm.0, wide(SERVICE).as_ptr(), access) })
    }

    fn owned(handle: SC_HANDLE) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    pub fn start(&self) -> io::Result<()> {
        // SAFETY: valid service handle; no start arguments.
        match check(unsafe { StartServiceW(self.0, 0, null()) }) {
            Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_ALREADY_RUNNING as i32) => Ok(()),
            result => result,
        }
    }

    pub fn status(&self) -> io::Result<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        // SAFETY: writable output structures with the correct length.
        check(unsafe {
            QueryServiceStatusEx(
                self.0,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        })?;
        Ok(status)
    }

    pub fn disable(&self) -> io::Result<()> {
        // SAFETY: SCM handle with CHANGE_CONFIG. Only the start type is changed.
        check(unsafe {
            ChangeServiceConfigW(
                self.0,
                SERVICE_NO_CHANGE,
                SERVICE_DISABLED,
                SERVICE_NO_CHANGE,
                null(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
                null(),
            )
        })
    }

    pub fn delete(&self) -> io::Result<()> {
        // SAFETY: live SCM handle with DELETE access to the fixed service name.
        check(unsafe { DeleteService(self.0) })
    }

    pub fn image_command(&self) -> io::Result<String> {
        let mut bytes = 0;
        // SAFETY: ask for the required buffer size.
        unsafe { QueryServiceConfigW(self.0, null_mut(), 0, &mut bytes) };
        if bytes < size_of::<QUERY_SERVICE_CONFIGW>() as u32 || bytes > 8192 {
            return Err(invalid("unexpected SCM config size"));
        }
        let mut config = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        // SAFETY: pointer alignment and byte capacity are sufficient.
        check(unsafe {
            QueryServiceConfigW(self.0, config.as_mut_ptr().cast(), bytes, &mut bytes)
        })?;
        let raw = unsafe { &*config.as_ptr().cast::<QUERY_SERVICE_CONFIGW>() };
        let address = raw.lpBinaryPathName as usize;
        let base = config.as_ptr() as usize;
        let end = base + config.len() * size_of::<usize>();
        if address < base || address >= end || address % 2 != 0 {
            return Err(invalid("invalid image path pointer from SCM"));
        }
        // SAFETY: pointer is in the live config buffer, with checked length and alignment.
        let data = unsafe { std::slice::from_raw_parts(raw.lpBinaryPathName, (end - address) / 2) };
        let n = data
            .iter()
            .position(|&c| c == 0)
            .ok_or_else(|| invalid("unterminated SCM image path"))?;
        let command = String::from_utf16(&data[..n]).map_err(io::Error::other)?;
        if raw.dwServiceType != SERVICE_WIN32_OWN_PROCESS {
            return Err(invalid("unexpected S5 service type"));
        }
        Ok(command)
    }

    pub fn stop_and_wait(&self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut requested = false;
        while Instant::now() < deadline {
            let status = self.status()?;
            if status.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            if !requested
                && status.dwCurrentState != SERVICE_STOP_PENDING
                && status.dwControlsAccepted & SERVICE_ACCEPT_STOP != 0
            {
                let mut stopped = SERVICE_STATUS::default();
                // SAFETY: live SCM handle and output status. DISABLED prevents another start.
                match check(unsafe { ControlService(self.0, SERVICE_CONTROL_STOP, &mut stopped) }) {
                    Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_NOT_ACTIVE as i32) => (),
                    result => result?,
                }
                requested = true;
            }
            sleep(Duration::from_millis(200));
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: owned SCM handle.
        unsafe { CloseServiceHandle(self.0) };
    }
}
