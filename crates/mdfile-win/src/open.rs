//! One `OpenController` per application. On an explicit file activation
//! (Enter/double-click), pass the current row and a host wake callback to
//! `activate`. Surface immediate errors and drain `poll` on host wakes,
//! independently of listing generations. No automatic retries or queued opens.

use mdfile_core::listing::{PanePhase, real::RealPaneListing};
use mdshared_app::dirlist::{Kind, ReparseKind};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

type Dispatcher = dyn Fn(&Path, &OpenGuard) -> io::Result<()> + Send + Sync;

struct OpenGuard {
    retired: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
}

fn check_root(guard: &OpenGuard) -> io::Result<()> {
    if guard.closing.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if guard.retired.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Drive changed before opening",
        ));
    }
    Ok(())
}

/// Disabled by default. Shell dispatch requires explicit opt-in at construction.
#[derive(Default)]
pub struct OpenController {
    closing: Arc<AtomicBool>,
    pending: Option<mpsc::Receiver<io::Result<()>>>,
    dispatcher: Option<Arc<Dispatcher>>,
    root: Option<(char, Arc<AtomicBool>)>,
}

impl OpenController {
    /// Stop admission and invalidate preflight without retiring the shared
    /// drive identity for other users or waiting for a shell handoff.
    pub fn close(&self) {
        self.closing.store(true, Ordering::Release);
    }

    pub fn system() -> Self {
        Self {
            dispatcher: Some(Arc::new(dispatch)),
            ..Self::default()
        }
    }

    /// Substitute the worker operation, retaining row validation, admission and wakes.
    pub fn with_dispatch(run: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static) -> Self {
        Self::with_preflight(|| {}, run)
    }

    /// Inject a worker preflight and a fake final handoff independently.
    pub fn with_preflight(
        before: impl Fn() + Send + Sync + 'static,
        run: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            dispatcher: Some(Arc::new(move |path, retired| {
                before();
                check_root(retired)?;
                run(path)
            })),
            ..Self::default()
        }
    }

    pub fn retire(&self, update: &mdfile_core::sidebar::DriveUpdate) {
        if let Some((letter, flag)) = &self.root
            && update.changed(*letter)
        {
            flag.store(true, Ordering::Release);
        }
    }

    /// Accept only a file in the current committed local listing. Never call
    /// from address parsing, startup, session restore, or selection changes.
    pub fn activate(
        &mut self,
        pane: &RealPaneListing,
        row: usize,
        retirement: impl FnOnce(char) -> Arc<AtomicBool>,
        wake: impl FnOnce() + Send + 'static,
    ) -> io::Result<()> {
        let path = activation_path(pane, row)?;
        let run = self.dispatcher.clone().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "File opening is disabled in this build",
            )
        })?;
        let root = match pane
            .content_location()
            .and_then(|l| l.as_folder())
            .map(|f| f.root())
        {
            Some(mdfile_core::location::PathRoot::Drive(c)) => Some((*c, retirement(*c))),
            _ => None,
        };
        let retired = root
            .as_ref()
            .map(|(_, flag)| flag.clone())
            .unwrap_or_default();
        let guard = OpenGuard {
            retired,
            closing: self.closing.clone(),
        };
        check_root(&guard)?;
        self.start(path, wake, move |path| {
            check_root(&guard)?;
            run(path, &guard)
        })?;
        self.root = root;
        Ok(())
    }

    fn start(
        &mut self,
        path: PathBuf,
        wake: impl FnOnce() + Send + 'static,
        run: impl FnOnce(&Path) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        if self.pending.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another file is still opening",
            ));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("mdfile-open".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&path)))
                    .unwrap_or_else(|_| Err(io::Error::other("File open worker failed")));
                if tx.send(result).is_ok() {
                    wake();
                }
            })?;
        self.pending = Some(rx);
        Ok(())
    }

    /// Exactly one result per accepted activation. Dropping the controller
    /// never waits for the shell, even if an association handler stalls.
    pub fn poll(&mut self) -> Option<io::Result<()>> {
        let result = match self.pending.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(io::Error::other("File open worker stopped"))
            }
        };
        self.pending = None;
        self.root = None;
        Some(result)
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Select a local file to open")
}

fn activation_path(pane: &RealPaneListing, row: usize) -> io::Result<PathBuf> {
    let PanePhase::Ready { location } = pane.phase() else {
        return Err(invalid());
    };
    let entry = pane.row(row).ok_or_else(invalid)?;
    if pane.reachability().is_remote_location(location)
        || entry.kind != Kind::File
        || entry.attributes.offline
        || entry.attributes.placeholder
        || entry.attributes.reparse != ReparseKind::None
    {
        return Err(invalid());
    }
    pane.path_at(row).ok_or_else(invalid)
}

#[cfg(not(windows))]
fn dispatch(_: &Path, _: &OpenGuard) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn wide_file(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    // Only absolute drive paths. Reject ambiguous components rather than
    // passing a different name after Win32 path normalization.
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || &bytes[1..3] != b":\\"
        || bytes[3..].split(|&b| b == b'\\').any(|part| {
            // A device stem is always valid UTF-8, even if the extension
            // contains an unpaired surrogate. Never convert the path to text.
            let stem = part.split(|&b| b == b'.').next().unwrap_or_default();
            part.is_empty()
                || std::str::from_utf8(stem)
                    .is_ok_and(mdfile_core::address::is_windows_reserved_device_name)
                || matches!(part.last(), Some(b'.' | b' '))
                || part.iter().any(|&b| b < 32 || b"\":/*?<>|".contains(&b))
        })
    {
        return Err(invalid());
    }
    Ok(path.as_os_str().encode_wide().chain([0]).collect())
}

#[cfg(windows)]
fn drive_type(root: &[u16; 4]) -> u32 {
    assert_eq!(root[3], 0);
    // SAFETY: checked NUL terminator.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) }
}

#[cfg(windows)]
fn attributes(prefix: &[u16]) -> io::Result<u32> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    assert_eq!(prefix.last(), Some(&0));
    // SAFETY: NUL-terminated prefix. Query the link itself, without opening
    // file contents or asking the system to resolve its target.
    let bits = unsafe { GetFileAttributesW(prefix.as_ptr()) };
    if bits == INVALID_FILE_ATTRIBUTES {
        Err(io::Error::last_os_error())
    } else {
        Ok(bits)
    }
}

/// Inspect each component as the final name before using it as a parent.
/// Reject all reparse points (including junctions and cloud placeholders).
/// This is a path-based preflight, not a handle-based guarantee: a drive or
/// parent can change between queries or before the shell resolves the path.
/// It cannot detect ordinary file replacement or constrain a shortcut's
/// destination or the associated application's own I/O.
#[cfg(windows)]
fn checked_dispatch(
    path: &Path,
    drive: impl FnOnce(&[u16; 4]) -> u32,
    mut query: impl FnMut(&[u16]) -> io::Result<u32>,
    execute: impl FnOnce(&[u16]) -> io::Result<()>,
) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_UNPINNED,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };
    let mut file = wide_file(path)?;
    let root = [file[0], file[1], file[2], 0];
    if !matches!(
        drive(&root),
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
    ) {
        return Err(invalid());
    }
    const UNSAFE_ATTRIBUTES: u32 = FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_DEVICE
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_UNPINNED;
    let leaf = file.len() - 1;
    for end in 3..=leaf {
        if end != 3 && end != leaf && file[end] != b'\\' as u16 {
            continue;
        }
        let saved = std::mem::replace(&mut file[end], 0);
        let bits = query(&file[..=end])?;
        file[end] = saved;
        if bits & UNSAFE_ATTRIBUTES != 0 || (bits & FILE_ATTRIBUTE_DIRECTORY != 0) != (end != leaf)
        {
            return Err(invalid());
        }
    }
    execute(&file)
}

#[cfg(windows)]
fn dispatch(path: &Path, retired: &OpenGuard) -> io::Result<()> {
    use windows_sys::Win32::{
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
        UI::{
            Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    // SAFETY: fresh worker STA, no reserved argument. Balance both S_OK and
    // S_FALSE. NOASYNC finishes dispatch before this thread exits (no loop).
    unsafe {
        let hr = CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        if hr < 0 {
            return Err(io::Error::other(format!(
                "Could not initialize COM ({hr:#x})"
            )));
        }
        let result = checked_dispatch(path, drive_type, attributes, |file| {
            // Null verb selects the default association. No parameters, command
            // construction, environment expansion, or process handle requested.
            // All other fields permit zero; file stays alive through the call.
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
                lpFile: file.as_ptr(),
                nShow: SW_SHOWNORMAL,
                ..std::mem::zeroed()
            };
            check_root(retired)?;
            if ShellExecuteExW(&mut info) == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
        CoUninitialize();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn activation_uses_only_the_current_file_row() {
        use mdfile_core::{
            address::{NoEnv, parse_address},
            listing::real::real_pane_listing,
            net::NetServices,
        };
        use std::{fs, time::Instant};
        let root = std::env::temp_dir().join(format!("mdfile-open-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("İ & %TEMP%.txt");
        fs::write(&file, []).unwrap();
        let folder = root.join("folder.exe");
        fs::create_dir(&folder).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut pane = real_pane_listing(&NetServices::default(), move || {
            let _ = tx.try_send(());
        });
        let location = |p: &Path| parse_address(p.to_str().unwrap(), None, &NoEnv).unwrap();
        pane.navigate(location(&root), Instant::now());
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let now = Instant::now();
            pane.poll(now);
            if matches!(pane.phase(), PanePhase::Ready { .. }) {
                break;
            }
            assert!(now < end, "{:?}", pane.phase());
            let at = pane.next_deadline().unwrap_or(end).min(end);
            let _ = rx.recv_timeout(at.saturating_duration_since(now));
        }
        let rows = pane.listing().unwrap();
        let index = rows.row_of(&file).unwrap();
        assert_eq!(activation_path(&pane, index).unwrap(), file);
        assert!(activation_path(&pane, rows.row_of(&folder).unwrap()).is_err());
        assert!(activation_path(&pane, rows.len()).is_err());
        pane.navigate(location(&folder), Instant::now());
        assert!(activation_path(&pane, index).is_err());
        drop(pane);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stalled_handler_is_bounded_and_errors_wake_once() {
        let mut controller = OpenController::default();
        let (release, hold) = mpsc::channel();
        let (wake, wakes) = mpsc::channel();
        let path = PathBuf::from(r"C:\A & B\%TEMP% (1).txt");
        let ui = thread::current().id();
        controller
            .start(
                path.clone(),
                move || wake.send(()).unwrap(),
                move |received| {
                    assert_ne!(thread::current().id(), ui);
                    assert_eq!(received, path);
                    hold.recv().unwrap();
                    Err(io::ErrorKind::PermissionDenied.into())
                },
            )
            .unwrap();
        assert!(controller.poll().is_none());
        assert_eq!(
            controller
                .start("other".into(), || {}, |_| panic!())
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        release.send(()).unwrap();
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            controller.poll().unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(controller.poll().is_none());
        let (wake, wakes) = mpsc::channel();
        controller
            .start("next".into(), move || wake.send(()).unwrap(), |_| Ok(()))
            .unwrap();
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        controller.poll().unwrap().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn reserved_devices_fail_before_drive_or_file_queries() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        for device in ["NUL.txt", "CON", "com¹.log", "lPt²", "PRN .txt", "AUX"] {
            for path in [format!(r"C:\work\{device}"), format!(r"C:\{device}\ok.txt")] {
                assert!(
                    checked_dispatch(
                        Path::new(&path),
                        |_| panic!("{path}"),
                        |_| panic!(),
                        |_| panic!()
                    )
                    .is_err()
                );
            }
        }
        let mut raw: Vec<_> = r"C:\NUL.".encode_utf16().collect();
        raw.push(0xd800);
        assert!(wide_file(Path::new(&OsString::from_wide(&raw))).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn stops_before_descending_through_redirection_or_recall_hints() {
        use windows_sys::Win32::{Storage::FileSystem::*, System::WindowsProgramming::DRIVE_FIXED};
        for flag in [
            FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_UNPINNED,
        ] {
            let mut prefixes = [r"C:\", r"C:\parent"].into_iter();
            let result = checked_dispatch(
                Path::new(r"C:\parent\file"),
                |_| DRIVE_FIXED,
                |prefix| {
                    let expected = prefixes.next().expect("descended past rejected parent");
                    assert!(
                        prefix
                            .iter()
                            .copied()
                            .eq(expected.encode_utf16().chain([0]))
                    );
                    Ok(FILE_ATTRIBUTE_DIRECTORY | if prefixes.len() == 0 { flag } else { 0 })
                },
                |_| panic!("dispatched"),
            );
            assert!(result.is_err());
            assert_eq!(prefixes.len(), 0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn rejects_reparse_leaf_after_ordinary_parents_without_link_privileges() {
        use windows_sys::Win32::{Storage::FileSystem::*, System::WindowsProgramming::DRIVE_FIXED};
        let mut attributes = [
            FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT,
        ]
        .into_iter();
        let result = checked_dispatch(
            Path::new(r"C:\parent\item.txt"),
            |_| DRIVE_FIXED,
            |_| Ok(attributes.next().unwrap()),
            |_| panic!("dispatched a reparse leaf"),
        );
        assert_eq!(attributes.len(), 0);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(windows)]
    #[test]
    fn preflight_rechecks_local_file_and_ancestors_at_dispatch() {
        use std::{
            fs,
            os::windows::fs::{symlink_dir, symlink_file},
        };
        use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;
        let root = std::env::temp_dir().join(format!("mdfile-links-{}", std::process::id()));
        let dir = root.join("listed");
        let other = root.join("other");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&other).unwrap();
        let file = dir.join("item.txt");
        let target = other.join("item.txt");
        fs::write(&file, []).unwrap();
        fs::write(&target, []).unwrap();
        let check = || {
            checked_dispatch(&file, drive_type, attributes, |wide| {
                assert_eq!(wide, wide_file(&file).unwrap());
                Ok(())
            })
        };
        check().unwrap();
        assert!(checked_dispatch(&file, |_| DRIVE_REMOTE, |_| panic!(), |_| panic!()).is_err());
        fs::remove_file(&file).unwrap();
        // Developer Mode or SeCreateSymbolicLinkPrivilege is needed for real
        // symlinks. The synthetic prefix test above runs without either.
        if let Err(e) = symlink_file(&target, &file) {
            fs::remove_dir_all(root).unwrap();
            assert_eq!(e.raw_os_error(), Some(1314), "{e}");
            eprintln!("Skipping symlink checks: Windows symlink privilege unavailable");
            return;
        }
        let replaced = check();
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&dir).unwrap();
        symlink_dir(&other, &dir).unwrap();
        let redirected = check();
        fs::remove_dir(&dir).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(
            replaced.is_err() && redirected.is_err(),
            "leaf: {replaced:?}, ancestor: {redirected:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn shell_input_is_exact_wide_file_only() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        for bad in [
            "",
            "a.txt",
            r"C:relative",
            r"C:\",
            r"\\server\share\a",
            r"\\?\C:\a",
            r"\\.\device",
            "https://example.org",
            "shell:home",
            "C:\\a\0b",
            r"C:\..\a",
            r"C:\a:stream",
            r"C:\file.",
        ] {
            assert!(wide_file(Path::new(bad)).is_err(), "{bad}");
        }
        let mut raw: Vec<_> = r"C:\%TMP%\İ & ".encode_utf16().collect();
        raw.push(0xd800);
        let path = PathBuf::from(OsString::from_wide(&raw));
        raw.push(0);
        assert_eq!(wide_file(&path).unwrap(), raw);
    }
}
