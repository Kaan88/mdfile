//! Fixed `shell:` aliases only. Called after first paint, on a cancellable worker.
//! Never feed a draft, a filesystem path or an arbitrary command line to a shell.

use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alias {
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Profile,
    ControlPanelFolder,
    RecycleBinFolder,
    MyComputerFolder,
}

impl Alias {
    pub const ALL: [Self; 10] = [
        Self::Desktop,
        Self::Documents,
        Self::Downloads,
        Self::Music,
        Self::Pictures,
        Self::Videos,
        Self::Profile,
        Self::ControlPanelFolder,
        Self::RecycleBinFolder,
        Self::MyComputerFolder,
    ];

    pub fn address(self) -> String {
        format!("shell:{self:?}")
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|a| a.address().eq_ignore_ascii_case(text.trim()))
    }

    pub fn virtual_folder(self) -> bool {
        matches!(
            self,
            Self::ControlPanelFolder | Self::RecycleBinFolder | Self::MyComputerFolder
        )
    }

    /// Returns the actual (possibly redirected) path, or `None` after handing a virtual
    /// folder to Windows Explorer. No verification here: the stat gets its own server permit.
    #[cfg(windows)]
    pub fn resolve(self) -> io::Result<Option<String>> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
        use windows_sys::Win32::UI::Shell::*;
        let id = match self {
            Self::Desktop => FOLDERID_Desktop,
            Self::Documents => FOLDERID_Documents,
            Self::Downloads => FOLDERID_Downloads,
            Self::Music => FOLDERID_Music,
            Self::Pictures => FOLDERID_Pictures,
            Self::Videos => FOLDERID_Videos,
            Self::Profile => FOLDERID_Profile,
            _ => {
                let mut buf = [0u16; 32768];
                // SAFETY: writable buffer of the given size, checked before slicing.
                let n =
                    unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
                if n == 0 || n >= buf.len() {
                    return Err(io::Error::last_os_error());
                }
                let root = String::from_utf16(&buf[..n]).map_err(|_| io::ErrorKind::InvalidData)?;
                std::process::Command::new(std::path::Path::new(&root).join("explorer.exe"))
                    .arg(self.address())
                    .spawn()?;
                return Ok(None);
            }
        };
        let mut ptr = std::ptr::null_mut();
        // SAFETY: valid GUID and out pointer, current user. The returned allocation is
        // NUL-terminated on success and must be freed even on failure.
        unsafe {
            let hr = SHGetKnownFolderPath(
                &id,
                KF_FLAG_DONT_VERIFY as u32,
                std::ptr::null_mut(),
                &mut ptr,
            );
            let result = if hr < 0 || ptr.is_null() {
                Err(io::Error::other(format!(
                    "Known folder unavailable ({hr:#x})"
                )))
            } else {
                let mut len = 0;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16(std::slice::from_raw_parts(ptr, len))
                    .map(Some)
                    .map_err(|_| io::ErrorKind::InvalidData.into())
            };
            CoTaskMemFree(ptr.cast());
            result
        }
    }

    #[cfg(not(windows))]
    pub fn resolve(self) -> io::Result<Option<String>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[test]
fn virtual_handoff_accepts_only_an_exact_alias() {
    assert_eq!(
        Alias::parse("SHELL:recyclebinfolder"),
        Some(Alias::RecycleBinFolder)
    );
    assert_eq!(Alias::parse("shell:ControlPanelFolder /extra"), None);
    assert_eq!(Alias::parse("shell:calc.exe"), None);
}
