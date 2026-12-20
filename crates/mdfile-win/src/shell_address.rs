//! Fixed `shell:` aliases and explicit recovery actions on cancellable workers.
//! Never pass a draft or arbitrary command line to the shell.

use mdfile_core::{completion::FileTarget, location::FolderPath};
use std::io;

/// Only explicit recovery commands. Never pass a failed address draft to the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    NetworkSettings,
    Explorer(FolderPath),
}

#[cfg(any(windows, test))]
fn valid_folder(path: &FolderPath) -> bool {
    use mdfile_core::location::PathRoot;
    fn valid(s: &str) -> bool {
        let stem = s
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        !s.is_empty()
            && !s.ends_with([' ', '.'])
            && !s
                .chars()
                .any(|c| c.is_control() || r#"\<>:"/|?*,%"#.contains(c))
            && !matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.chars().count() == 4
                && stem.ends_with([
                    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                ]))
    }
    let root = match path.root() {
        PathRoot::Drive(c) => c.is_ascii_alphabetic(),
        PathRoot::Unc { server, share } => {
            valid(server) && valid(share) && !share.eq_ignore_ascii_case("pipe")
        }
        PathRoot::Posix => false,
    };
    root && path.segments().iter().all(|s| valid(s))
}

#[cfg(any(windows, test))]
fn recovery_arg(action: Recovery) -> io::Result<String> {
    match action {
        Recovery::NetworkSettings => Ok("ms-settings:network-status".into()),
        Recovery::Explorer(folder) if valid_folder(&folder) => {
            let mut arg = folder.to_path_string();
            if !arg.ends_with('\\') {
                arg.push('\\');
            }
            // Keep directory syntax through dispatch, even if the target changes.
            if !std::fs::metadata(&arg)?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            Ok(arg)
        }
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

#[cfg(windows)]
fn explorer() -> io::Result<std::process::Command> {
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
    let mut buf = [0u16; 32768];
    // SAFETY: writable buffer of the given size, checked before slicing.
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    let root = String::from_utf16(&buf[..n]).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(std::process::Command::new(
        std::path::Path::new(&root).join("explorer.exe"),
    ))
}

/// Worker only. Check cancellation and deadline before preparation and
/// immediately before handoff. Folder recovery also guards drive identity.
pub fn recover_with<T, F: FnOnce() -> io::Result<()>>(
    action: T,
    cancel: &mdfile_core::net::CancelSignal,
    deadline: std::time::Instant,
    retired: Option<&std::sync::atomic::AtomicBool>,
    prepare: impl FnOnce(T) -> io::Result<F>,
) -> io::Result<()> {
    let check = || {
        if cancel.is_cancelled() || std::time::Instant::now() >= deadline {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        if retired.is_some_and(|token| token.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(io::Error::other("Drive changed before opening the folder."));
        }
        Ok(())
    };
    check()?;
    let dispatch = prepare(action)?;
    check()?;
    dispatch()
}

#[cfg(windows)]
pub fn recover(
    action: Recovery,
    cancel: &mdfile_core::net::CancelSignal,
    deadline: std::time::Instant,
    retired: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<()> {
    recover_with(action, cancel, deadline, retired, |action| {
        let arg = recovery_arg(action)?;
        let mut command = explorer()?;
        command.arg(arg);
        Ok(move || command.spawn().map(|_| ()))
    })
}

#[cfg(not(windows))]
pub fn recover(
    _: Recovery,
    _: &mdfile_core::net::CancelSignal,
    _: std::time::Instant,
    _: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Worker-only. Ask the containing filesystem for the stored name, including Unicode case
/// and short-name expansion. Canonicalizing would follow links and select the wrong entry.
#[cfg(windows)]
pub fn resolve_file(path: &FolderPath) -> io::Result<FileTarget> {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FindClose, FindFirstFileW, WIN32_FIND_DATAW},
    };
    let raw = path.to_path_string();
    if raw.contains(['*', '?', '\0']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let prefix = if path.is_unc() { r"\\?\UNC\" } else { r"\\?\" };
    let wide: Vec<u16> = prefix
        .encode_utf16()
        .chain(raw.trim_start_matches('\\').encode_utf16())
        .chain([0])
        .collect();
    let mut data = std::mem::MaybeUninit::<WIN32_FIND_DATAW>::uninit();
    // SAFETY: NUL-terminated exact path, writable result. Close every valid search handle
    // once, and read only the initialized data returned on success.
    let data = unsafe {
        let handle = FindFirstFileW(wide.as_ptr(), data.as_mut_ptr());
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        FindClose(handle);
        data.assume_init()
    };
    let len = data
        .cFileName
        .iter()
        .position(|&u| u == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    let name =
        String::from_utf16(&data.cFileName[..len]).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(FileTarget {
        name,
        hidden: data.dwFileAttributes & FILE_ATTRIBUTE_HIDDEN != 0,
    })
}

#[cfg(not(windows))]
pub fn resolve_file(path: &FolderPath) -> io::Result<FileTarget> {
    let name = path
        .leaf_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .to_owned();
    Ok(FileTarget {
        hidden: name.starts_with('.'),
        name,
    })
}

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

    /// Only explicit submission can hand a virtual folder to Explorer.
    pub fn open_virtual(
        self,
        cancel: &mdfile_core::net::CancelSignal,
        deadline: std::time::Instant,
    ) -> io::Result<()> {
        if !self.virtual_folder() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        {
            recover_with(self, cancel, deadline, None, |alias| {
                let mut command = explorer()?;
                command.arg(alias.address());
                Ok(move || command.spawn().map(|_| ()))
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (cancel, deadline);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// Lookup only. Virtual aliases have no filesystem path. The stat of
    /// any resolved folder gets its own server permit.
    #[cfg(windows)]
    pub fn resolve(self) -> io::Result<Option<String>> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::*;
        let id = match self {
            Self::Desktop => FOLDERID_Desktop,
            Self::Documents => FOLDERID_Documents,
            Self::Downloads => FOLDERID_Downloads,
            Self::Music => FOLDERID_Music,
            Self::Pictures => FOLDERID_Pictures,
            Self::Videos => FOLDERID_Videos,
            Self::Profile => FOLDERID_Profile,
            _ => return Ok(None),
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
fn recovery_is_folder_only_and_never_parses_commands() {
    use mdfile_core::location::PathRoot;
    let root = FolderPath::new(PathRoot::Drive('C'), vec![]);
    for bad in [
        r"..", r".", r"x\y", r"foo:bar", "a\0b", "/select,", "bad\"", "%windir%", "a.", "NUL.txt",
        "com1",
    ] {
        assert!(!valid_folder(&root.join_segment(bad)), "{bad}");
    }
    assert!(!valid_folder(&FolderPath::new(
        PathRoot::unc("?", "C:"),
        vec![]
    )));
    assert_eq!(
        recovery_arg(Recovery::NetworkSettings).unwrap(),
        "ms-settings:network-status"
    );
    #[cfg(windows)]
    {
        use mdfile_core::address::{NoEnv, parse_address};
        let dir = std::env::temp_dir().join(format!("mdfile recovery & {}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let folder = parse_address(dir.to_str().unwrap(), None, &NoEnv)
            .unwrap()
            .as_folder()
            .unwrap()
            .clone();
        assert_eq!(
            recovery_arg(Recovery::Explorer(folder.clone())).unwrap(),
            format!("{}\\", dir.display())
        );
        std::fs::write(dir.join("file.txt"), []).unwrap();
        assert!(recovery_arg(Recovery::Explorer(folder.join_segment("file.txt"))).is_err());
        std::fs::remove_dir_all(dir).unwrap();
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
