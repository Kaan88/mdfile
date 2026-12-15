//! One `OpenController` per application. On an explicit file activation
//! (Enter/double-click), pass the current row and a host wake callback to
//! `activate`. Surface immediate errors and drain `poll` on host wakes,
//! independently of listing generations. No automatic retries or queued opens.

use mdfile_core::listing::{PanePhase, real::RealPaneListing};
use mdshared_app::dirlist::Kind;
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

#[derive(Default)]
pub struct OpenController {
    pending: Option<mpsc::Receiver<io::Result<()>>>,
}

impl OpenController {
    /// Accept only a file in the current committed local listing. Never call
    /// from address parsing, startup, session restore, or selection changes.
    pub fn activate(
        &mut self,
        pane: &RealPaneListing,
        row: usize,
        wake: impl FnOnce() + Send + 'static,
    ) -> io::Result<()> {
        self.start(activation_path(pane, row)?, wake, dispatch)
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
    if pane.reachability().is_remote_location(location)
        || !pane.row(row).is_some_and(|e| e.kind == Kind::File)
    {
        return Err(invalid());
    }
    pane.path_at(row).ok_or_else(invalid)
}

#[cfg(not(windows))]
fn dispatch(_: &Path) -> io::Result<()> {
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
            part.is_empty()
                || matches!(part.last(), Some(b'.' | b' '))
                || part.iter().any(|&b| b < 32 || b"\":/*?<>|".contains(&b))
        })
    {
        return Err(invalid());
    }
    Ok(path.as_os_str().encode_wide().chain([0]).collect())
}

#[cfg(windows)]
fn dispatch(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::{
        Storage::FileSystem::GetDriveTypeW,
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
        },
        UI::{
            Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    let file = wide_file(path)?;
    // Recheck unclassified and newly mapped drives on the worker only.
    let root = [file[0], file[1], file[2], 0];
    // SAFETY: root is a NUL-terminated drive root.
    let drive = unsafe { GetDriveTypeW(root.as_ptr()) };
    if !matches!(
        drive,
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
    ) || !path.metadata()?.is_file()
    {
        return Err(invalid());
    }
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
        let result = if ShellExecuteExW(&mut info) == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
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
