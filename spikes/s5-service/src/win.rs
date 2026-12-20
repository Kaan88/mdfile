use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::mem::{ManuallyDrop, offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::ptr::{null, null_mut};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_INFORMATION_CLASS, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    FileLinkInformation, FileRenameInformation, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE,
    RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub fn wide(path: impl AsRef<OsStr>) -> Vec<u16> {
    path.as_ref().encode_wide().chain([0]).collect()
}

pub fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy)]
pub struct MemoryUsage {
    pub private_bytes: usize,
    pub peak_pagefile_bytes: usize,
}

pub fn memory_usage() -> io::Result<MemoryUsage> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: pseudo-handle for this process and a writable extended counter structure.
    check(unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            counters.cb,
        )
    })?;
    Ok(MemoryUsage {
        private_bytes: counters.PrivateUsage,
        peak_pagefile_bytes: counters.PeakPagefileUsage,
    })
}

pub fn check(ok: i32) -> io::Result<()> {
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub struct Handle(pub HANDLE);

impl Handle {
    pub fn into_file(self) -> File {
        // SAFETY: transfer the owned handle and prevent its original destructor from closing it.
        unsafe { File::from_raw_handle(ManuallyDrop::new(self).0) }
    }

    pub fn new(raw: HANDLE) -> io::Result<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }

    pub fn open(path: &str, access: u32, flags: u32) -> io::Result<Self> {
        // SAFETY: NUL-terminated path and null optional pointers. The handle is owned.
        Self::new(unsafe {
            CreateFileW(
                wide(path).as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                flags,
                null_mut(),
            )
        })
    }

    pub fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let mut returned = 0;
        // SAFETY: each live buffer has the supplied length; synchronous handle.
        check(unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut returned,
                null_mut(),
            )
        })?;
        Ok(returned as usize)
    }

    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let offset = i64::try_from(offset).map_err(|_| invalid("volume offset overflow"))?;
        // SAFETY: the handle is synchronous and this is its only reader.
        check(unsafe { SetFilePointerEx(self.0, offset, null_mut(), FILE_BEGIN) })?;
        let mut got = 0;
        // SAFETY: writable buffer with the given length; caller aligns raw I/O.
        check(unsafe {
            ReadFile(
                self.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                null_mut(),
            )
        })?;
        if got as usize != buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short volume read",
            ));
        }
        Ok(())
    }
}

fn relative_name(name: &str) -> io::Result<Vec<u16>> {
    if name.is_empty()
        || name.len() > 255
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
    {
        return Err(invalid("expected a single literal filename"));
    }
    Ok(name.encode_utf16().collect())
}

pub fn open_child(
    parent: &Handle,
    name: &str,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
) -> io::Result<Handle> {
    let mut units = relative_name(name)?;
    let len = (units.len() * size_of::<u16>()) as u16;
    let name = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: units.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.0,
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the root handle, native structures and literal name stay live through the call.
    nt_check(unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
            &attributes,
            &mut status,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    })?;
    Handle::new(handle)
}

pub fn rename_child(file: HANDLE, parent: &Handle, name: &str, replace: bool) -> io::Result<()> {
    set_child_name(file, parent, name, replace, FileRenameInformation)
}

pub fn link_child(file: &Handle, parent: &Handle, name: &str) -> io::Result<()> {
    set_child_name(file.0, parent, name, false, FileLinkInformation)
}

fn set_child_name(
    file: HANDLE,
    parent: &Handle,
    name: &str,
    replace: bool,
    class: FILE_INFORMATION_CLASS,
) -> io::Result<()> {
    #[repr(C)]
    struct Destination {
        replace_existing: u32,
        root: HANDLE,
        name_len: u32,
        name: [u16; 255],
    }
    let name = relative_name(name)?;
    let mut destination = Destination {
        replace_existing: u32::from(replace),
        root: parent.0,
        name_len: (name.len() * size_of::<u16>()) as u32,
        name: [0; 255],
    };
    destination.name[..name.len()].copy_from_slice(&name);
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the native rename/link structures share this aligned prefix and sized name field.
    nt_check(unsafe {
        NtSetInformationFile(
            file,
            &mut status,
            (&destination as *const Destination).cast(),
            (offset_of!(Destination, name) as u32 + destination.name_len).max(size_of::<
                windows_sys::Wdk::Storage::FileSystem::FILE_RENAME_INFORMATION,
            >()
                as u32),
            class,
        )
    })
}

pub fn information(handle: HANDLE) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: live handle and writable structure.
    check(unsafe { GetFileInformationByHandle(handle, &mut info) })?;
    Ok(info)
}

pub fn delete_handle(handle: HANDLE) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the caller holds DELETE access and this marks the opened object for removal.
    check(unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    })
}

fn nt_check(status: NTSTATUS) -> io::Result<()> {
    if status >= 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned, valid handle.
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone, Debug)]
pub struct Volume {
    pub root: String,
    pub guid: String,
    pub serial: u32,
}

impl Volume {
    pub fn device(&self) -> &str {
        self.guid.trim_end_matches('\\')
    }

    pub fn drive(letter: char) -> io::Result<Self> {
        if !letter.is_ascii_uppercase() {
            return Err(invalid("expected a drive letter A-Z"));
        }
        let root = format!("{letter}:\\");
        let mut guid = [0u16; 64];
        // SAFETY: valid string and output buffer.
        check(unsafe {
            GetVolumeNameForVolumeMountPointW(
                wide(&root).as_ptr(),
                guid.as_mut_ptr(),
                guid.len() as u32,
            )
        })?;
        Self::fixed_ntfs(root, from_wide(&guid)).ok_or_else(|| invalid("drive is not fixed NTFS"))
    }

    fn fixed_ntfs(root: String, guid: String) -> Option<Self> {
        let path = wide(&root);
        let mut fs = [0u16; 16];
        let mut serial = 0;
        // SAFETY: NUL-terminated path and sized mutable outputs. DRIVE_FIXED is 3.
        if unsafe { GetDriveTypeW(path.as_ptr()) } != 3
            || unsafe {
                GetVolumeInformationW(
                    path.as_ptr(),
                    null_mut(),
                    0,
                    &mut serial,
                    null_mut(),
                    null_mut(),
                    fs.as_mut_ptr(),
                    fs.len() as u32,
                )
            } == 0
            || from_wide(&fs) != "NTFS"
        {
            return None;
        }
        Some(Self { root, guid, serial })
    }
}

fn from_wide(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())])
}

/// Enumerate volume GUIDs as well as letters, so a fixed NTFS partition with no letter is probed.
pub fn fixed_ntfs_volumes() -> io::Result<Vec<Volume>> {
    let letters: Vec<_> = ('A'..='Z')
        .filter_map(|letter| Volume::drive(letter).ok())
        .collect();
    let mut guid = [0u16; 64];
    // SAFETY: writable UTF-16 buffer, size in code units.
    let find = unsafe { FindFirstVolumeW(guid.as_mut_ptr(), guid.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut volumes = Vec::new();
    loop {
        let name = from_wide(&guid);
        let root = letters
            .iter()
            .find(|volume| volume.guid.eq_ignore_ascii_case(&name))
            .map_or_else(|| name.clone(), |volume| volume.root.clone());
        if let Some(volume) = Volume::fixed_ntfs(root, name) {
            volumes.push(volume);
        }
        // SAFETY: live enumeration and writable buffer.
        if unsafe { FindNextVolumeW(find, guid.as_mut_ptr(), guid.len() as u32) } == 0 {
            break;
        }
    }
    let end = io::Error::last_os_error();
    // SAFETY: owned enumeration handle.
    unsafe { FindVolumeClose(find) };
    if end.raw_os_error() != Some(18) {
        return Err(end);
    } // ERROR_NO_MORE_FILES
    volumes.sort_by(|a, b| a.root.cmp(&b.root));
    Ok(volumes)
}
