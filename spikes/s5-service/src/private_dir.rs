//! Privileged storage. The path is used only to obtain the directory lease; children are
//! opened, renamed and deleted relative to that lease, without following reparse points.
use crate::win::{
    Handle, check, delete_handle, information, invalid, open_child, rename_child, wide,
};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::Storage::FileSystem::{FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_OPEN};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;

pub const IMAGE: &str = "s5-service.exe";
const DIRECTORY_SDDL: &str = "O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

pub struct LocalMemory(pub *mut core::ffi::c_void);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        // SAFETY: Win32 allocated this pointer with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

pub fn descriptor(sddl: &str) -> io::Result<LocalMemory> {
    let mut descriptor = null_mut();
    // SAFETY: valid, terminated SDDL and writable output pointer.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    Ok(LocalMemory(descriptor))
}

pub struct PrivateDir {
    handle: Handle,
    path: PathBuf,
}

impl PrivateDir {
    pub fn open_for_removal(path: &Path) -> io::Result<Option<Self>> {
        match Self::open(path) {
            Ok(dir) => Ok(Some(dir)),
            Err(e) if matches!(e.raw_os_error(), Some(code) if code == ERROR_FILE_NOT_FOUND as i32 || code == ERROR_PATH_NOT_FOUND as i32) => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub fn create(path: &Path) -> io::Result<Self> {
        let sd = descriptor(DIRECTORY_SDDL)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        // SAFETY: valid security attributes and path. This call fails if the name exists.
        check(unsafe { CreateDirectoryW(wide(path).as_ptr(), &attributes) })?;
        Self::open(path)
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let handle = open_directory(path)?;
        let info = information(handle.0)?;
        if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            != FILE_ATTRIBUTE_DIRECTORY
        {
            return Err(invalid("private directory is not a plain directory"));
        }
        verify_acl(&handle)?;
        Ok(Self {
            handle,
            path: path.to_owned(),
        })
    }

    pub fn read(&self, name: &str) -> io::Result<File> {
        self.file(name, GENERIC_READ, FILE_OPEN, FILE_SHARE_READ)
    }

    pub fn create_file(&self, name: &str) -> io::Result<File> {
        self.file(name, GENERIC_READ | GENERIC_WRITE | DELETE, FILE_CREATE, 0)
    }

    fn file(&self, name: &str, access: u32, disposition: u32, share: u32) -> io::Result<File> {
        check_private_name(name)?;
        let file = open_child(
            &self.handle,
            name,
            access,
            share,
            disposition,
            FILE_NON_DIRECTORY_FILE,
        )?
        .into_file();
        let info = information(file.as_raw_handle())?;
        if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || info.nNumberOfLinks != 1
        {
            return Err(invalid(
                "private file is a reparse point, directory or hard link",
            ));
        }
        Ok(file)
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        match self.file(name, DELETE, FILE_OPEN, 0) {
            Ok(file) => delete_handle(file.as_raw_handle()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Replace a name in this same directory using the handle to the newly written file.
    pub fn replace(&self, file: &File, name: &str) -> io::Result<()> {
        check_private_name(name)?;
        rename_child(file.as_raw_handle(), &self.handle, name, true)
    }

    pub fn remove_directory(self) -> io::Result<()> {
        delete_handle(self.handle.0)
    }

    /// MoveFileEx's reboot API only accepts paths. Keep the protected directory and verified
    /// image open during scheduling. Program Files is the trusted parent through reboot.
    pub fn defer_image_removal(&self) -> io::Result<()> {
        let _image = self.file(
            IMAGE,
            FILE_READ_ATTRIBUTES,
            FILE_OPEN,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?;
        let queued = crate::pending::for_image_directory(&self.path)?;
        let image_queued = queued
            .iter()
            .any(|entry| entry.deletes(&self.path.join(IMAGE)));
        if !image_queued {
            defer_delete(&self.path.join(IMAGE))?;
        }
        if crate::pending::has_ordered_deletions(&queued, &self.path) {
            Ok(())
        } else {
            defer_delete(&self.path)
        }
    }
}

fn check_private_name(name: &str) -> io::Result<()> {
    if name.len() > 64 {
        return Err(invalid("private filename is too long"));
    }
    Ok(())
}

fn open_directory(path: &Path) -> io::Result<Handle> {
    // SAFETY: valid path. Opening the reparse point itself and denying share-delete leases
    // the directory name while the handle is held.
    Handle::new(unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            GENERIC_READ | GENERIC_WRITE | DELETE | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    })
}

fn verify_acl(handle: &Handle) -> io::Result<()> {
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut sd = null_mut();
    // SAFETY: outputs point into a descriptor allocated by GetSecurityInfo.
    let code = unsafe {
        GetSecurityInfo(
            handle.0,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let sd = LocalMemory(sd);
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor is live.
    check(unsafe { GetSecurityDescriptorControl(sd.0, &mut control, &mut revision) })?;
    if control & SE_DACL_PROTECTED == 0 || !trusted(owner) || dacl.is_null() {
        return Err(invalid("private directory has unexpected owner or DACL"));
    }
    let mut system = false;
    let mut admins = false;
    // SAFETY: descriptor owns the valid ACL and GetAce returns an in-bounds ACE pointer.
    for i in 0..u32::from(unsafe { (*dacl).AceCount }) {
        let mut raw = null_mut();
        check(unsafe { GetAce(dacl, i, &mut raw) })?;
        let header = unsafe { &*raw.cast::<ACE_HEADER>() };
        // ACCESS_ALLOWED_ACE_TYPE == 0. Fail closed for any other ACE type.
        if header.AceType != 0 || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() + 4
        {
            return Err(invalid("unexpected private directory ACE"));
        }
        let ace = unsafe { &*raw.cast::<ACCESS_ALLOWED_ACE>() };
        let sid = (&raw const ace.SidStart).cast_mut().cast();
        if !trusted(sid) {
            return Err(invalid("private directory ACL admits another account"));
        }
        system |= unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0;
        admins |= unsafe { IsWellKnownSid(sid, WinBuiltinAdministratorsSid) } != 0;
    }
    if !system || !admins {
        return Err(invalid(
            "private directory ACL is missing SYSTEM or Administrators",
        ));
    }
    Ok(())
}

fn trusted(sid: PSID) -> bool {
    // SAFETY: SIDs come from a security descriptor/ACE returned by the OS.
    !sid.is_null()
        && unsafe {
            IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        }
}

fn defer_delete(path: &Path) -> io::Result<()> {
    // SAFETY: live NUL-terminated path and null destination for deletion at reboot.
    check(unsafe { MoveFileExW(wide(path).as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn leases_relative_names_and_rejects_an_untrusted_directory() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("s5-native-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        assert!(PrivateDir::open(&path).is_err());
        // Exercise the same native child and rename calls under an ordinary ACL in this unit test.
        let lease = PrivateDir {
            handle: open_directory(&path).unwrap(),
            path: path.clone(),
        };
        let mut old = lease.create_file("C.index").unwrap();
        old.write_all(b"old").unwrap();
        drop(old);
        let mut file = lease.create_file("C.tmp").unwrap();
        file.write_all(b"new").unwrap();
        assert!(lease.read("..\\other").is_err());
        assert!(lease.read("C.tmp:stream").is_err());
        lease.replace(&file, "C.index").unwrap();
        drop(file);
        let mut value = String::new();
        lease
            .read("C.index")
            .unwrap()
            .read_to_string(&mut value)
            .unwrap();
        assert_eq!(value, "new");
        std::fs::hard_link(path.join("C.index"), path.join("link")).unwrap();
        assert!(lease.remove("C.index").is_err());
        std::fs::remove_file(path.join("link")).unwrap();
        lease.remove("C.index").unwrap();
        lease.remove_directory().unwrap();
        assert!(!path.exists());
        assert!(PrivateDir::open_for_removal(&path).unwrap().is_none());
    }

    #[test]
    fn fallback_treats_absent_directory_as_already_removed() {
        let absent = std::env::temp_dir().join(format!(
            "s5-absent-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(PrivateDir::open_for_removal(&absent).unwrap().is_none());
        assert!(
            PrivateDir::open_for_removal(&absent.join("data"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn fallback_refuses_existing_directory_with_untrusted_acl() {
        let path = std::env::temp_dir().join(format!(
            "s5-bad-acl-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        let result = PrivateDir::open_for_removal(&path);
        std::fs::remove_dir(&path).unwrap();
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("unexpected owner or DACL")
        );
    }

    #[test]
    fn refuses_a_junction_without_opening_its_target() {
        use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("s5-junction-{}-{nonce}", std::process::id()));
        let target = root.join("target");
        let link = root.join("link");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&link).unwrap();
        let target = target.canonicalize().unwrap();
        let display = target
            .to_str()
            .unwrap()
            .strip_prefix(r"\\?\")
            .unwrap_or(target.to_str().unwrap());
        let substitute = wide(format!(r"\??\{display}"));
        let print = wide(display);
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&0xa000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
        buffer.extend_from_slice(&(8 + (substitute.len() + print.len()) as u16 * 2).to_le_bytes());
        buffer.extend_from_slice(&0u16.to_le_bytes()); // reserved
        buffer.extend_from_slice(&0u16.to_le_bytes()); // substitute offset
        buffer.extend_from_slice(&((substitute.len() as u16 - 1) * 2).to_le_bytes());
        buffer.extend_from_slice(&(substitute.len() as u16 * 2).to_le_bytes());
        buffer.extend_from_slice(&((print.len() as u16 - 1) * 2).to_le_bytes());
        for unit in substitute.into_iter().chain(print) {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }

        let created = open_directory(&link)
            .and_then(|file| file.ioctl(FSCTL_SET_REPARSE_POINT, &buffer, &mut []));
        let result = PrivateDir::open_for_removal(&link);
        assert!(target.exists());
        std::fs::remove_dir(&target).unwrap();
        let dangling = PrivateDir::open_for_removal(&link);
        // Windows RemoveDirectoryW removes the junction itself. These are fresh test paths.
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir(&root).unwrap();
        created.unwrap();
        for result in [result, dangling] {
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("not a plain directory")
            );
        }
    }
}
