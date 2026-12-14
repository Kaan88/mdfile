//! Incoming and outgoing fixtures owned by one spike process.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{PCWSTR, PWSTR};

const NAMES: [&str; 6] = [
    "alpha.txt",
    "bravo.txt",
    "charlie.txt",
    "delta.txt",
    "echo.txt",
    "foxtrot.txt",
];
const INCOMING_NAMES: [&str; 2] = ["in-echo.txt", "in-foxtrot.txt"];

pub struct RunFiles {
    pub incoming: PathBuf,
    pub source: PathBuf,
    pub destination: PathBuf,
    // Deny delete sharing while using these paths, so a directory cannot be renamed or replaced.
    _directories: Vec<File>,
}

fn refuse_reparse(metadata: &fs::Metadata, path: &Path) -> io::Result<()> {
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other(format!(
            "refusing reparse point {}",
            path.display()
        )));
    }
    Ok(())
}

fn open_directory(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("opening {}: {e}", path.display())))?;
    let metadata = file.metadata()?;
    refuse_reparse(&metadata, path)?;
    if !metadata.is_dir() {
        return Err(io::Error::other(format!(
            "expected directory {}",
            path.display()
        )));
    }
    Ok(file)
}

pub(crate) fn open_temp() -> io::Result<(PathBuf, File)> {
    let temp = std::env::temp_dir();
    if !temp.is_absolute() {
        return Err(io::Error::other("the temp directory must be absolute"));
    }
    let ancestors: Vec<_> = temp.ancestors().skip(1).collect();
    for path in ancestors.into_iter().rev() {
        refuse_reparse(&fs::symlink_metadata(path)?, path)?;
    }
    let handle = open_directory(&temp)?;
    Ok((temp, handle))
}

fn create_directory(path: &Path) -> io::Result<File> {
    fs::create_dir(path)?;
    open_directory(path)
}

fn content(name: &str) -> String {
    format!("spike S3 test file {name}\n")
}

fn create_file(path: &Path, name: &str) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(content(name).as_bytes())
}

impl RunFiles {
    pub fn create() -> io::Result<Self> {
        let (temp, handle) = open_temp()?;
        let mut directories = vec![handle];
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let root = temp.join(format!("s3-ole-{}-{}", std::process::id(), unix.as_nanos()));
        let incoming = root.join("incoming");
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir(&root)?;
        crate::diagnostics::line(format_args!("S3 run directory: {}", root.display()));
        directories.push(open_directory(&root)?);
        directories.push(create_directory(&incoming)?);
        directories.push(create_directory(&source)?);
        directories.push(create_directory(&destination)?);
        for name in INCOMING_NAMES {
            create_file(&incoming.join(name), name)?;
        }
        for name in NAMES {
            create_file(&source.join(name), name)?;
        }
        Ok(Self {
            incoming,
            source,
            destination,
            _directories: directories,
        })
    }

    pub fn names(&self) -> &[&'static str; 6] {
        &NAMES
    }

    pub fn open_in_explorer(&self, dir: &Path) -> io::Result<()> {
        let windows =
            std::env::var_os("WINDIR").ok_or_else(|| io::Error::other("WINDIR is unset"))?;
        let exe = PathBuf::from(windows).join("explorer.exe");
        let mut command = OsString::from("\"");
        command.push(&exe);
        command.push("\" \"");
        command.push(dir);
        command.push("\"");
        let program: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
        let mut command: Vec<_> = command.encode_wide().chain([0]).collect();
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut child = PROCESS_INFORMATION::default();

        // SAFETY: both buffers are NUL-terminated, the command line is writable, and the
        // initialized structs outlive the call. Explorer gets no handles from the spike.
        unsafe {
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS::default(),
                None,
                PCWSTR::null(),
                &startup,
                &mut child,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
            let _ = CloseHandle(child.hThread);
            let _ = CloseHandle(child.hProcess);
        }
        Ok(())
    }

    pub fn pair(row: usize) -> [&'static str; 2] {
        let first = row & !1;
        [NAMES[first], NAMES[first + 1]]
    }

    pub fn check_destination(&self, pair: [&str; 2]) -> io::Result<()> {
        for name in pair {
            let path = self.destination.join(name);
            match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("already in Explorer destination: {}", path.display()),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn check_before(&self, pair: [&str; 2]) -> io::Result<()> {
        self.check_destination(pair)?;
        for name in pair {
            if !self.original_intact(name)? {
                return Err(io::Error::other(format!("source file changed: {name}")));
            }
        }
        Ok(())
    }

    pub fn original_intact(&self, name: &str) -> io::Result<bool> {
        matches_fixture(&self.source.join(name), name)
    }

    fn destination_contains_pair(&self, pair: [&str; 2]) -> bool {
        pair.into_iter()
            .all(|name| matches_fixture(&self.destination.join(name), name).unwrap_or(false))
    }

    pub fn wait_for_destination_pair(&self, pair: [&str; 2], timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self.destination_contains_pair(pair) {
                return true;
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return false;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
}

fn matches_fixture(path: &Path, name: &str) -> io::Result<bool> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let metadata = file.metadata()?;
    refuse_reparse(&metadata, path)?;
    let expected = content(name);
    let mut actual = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)?;
    Ok(actual == expected.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_is_exclusive_and_refuses_a_used_pair() {
        let files = RunFiles::create().unwrap();
        let pair = RunFiles::pair(1);
        assert_eq!(pair, RunFiles::pair(0));
        assert_eq!(RunFiles::pair(2), RunFiles::pair(3));
        assert_eq!(RunFiles::pair(4), RunFiles::pair(5));
        assert_eq!(
            NAMES,
            [pair, RunFiles::pair(2), RunFiles::pair(4)]
                .concat()
                .as_slice()
        );
        let name = pair[0];
        let source = files.source.join(name);
        let root = files.source.parent().unwrap().to_owned();
        let error = create_directory(&root).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            create_file(&source, name).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(files.original_intact(name).unwrap());
        for name in INCOMING_NAMES {
            assert!(matches_fixture(&files.incoming.join(name), name).unwrap());
        }
        files.check_before(pair).unwrap();
        assert!(!files.wait_for_destination_pair(pair, Duration::ZERO));
        create_file(&files.destination.join(name), name).unwrap();
        assert!(!files.wait_for_destination_pair(pair, Duration::ZERO));
        let second = files.destination.join(pair[1]);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(75));
                create_file(&second, pair[1]).unwrap();
            });
            assert!(files.wait_for_destination_pair(pair, Duration::from_secs(1)));
        });
        assert_eq!(
            files.check_before(pair).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let source = files.source.clone();
        let destination = files.destination.clone();
        let incoming = files.incoming.clone();
        drop(files);
        for name in pair {
            fs::remove_file(destination.join(name)).unwrap();
        }
        for name in INCOMING_NAMES {
            fs::remove_file(incoming.join(name)).unwrap();
        }
        for name in NAMES {
            fs::remove_file(source.join(name)).unwrap();
        }
        fs::remove_dir(source).unwrap();
        fs::remove_dir(destination).unwrap();
        fs::remove_dir(incoming).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
