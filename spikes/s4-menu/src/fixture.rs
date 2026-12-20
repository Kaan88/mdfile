//! A single-use S4 fixture directory and the file handles that keep its selection stable.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

const MARKER: &str = ".s4-fixture";
const PREFIX: &str = "s4-test";

pub struct Fixture {
    dir: PathBuf,
    resolved: PathBuf,
    _pins: Vec<File>,
}

pub struct CheckedFile {
    path: PathBuf,
    _pin: File,
}

fn marker(name: &str) -> String {
    format!("s4-menu fixture v1 {name}\n")
}

/// Create the marker and a text fixture in a new directory immediately under TEMP.
pub fn create() -> Result<PathBuf, String> {
    let id = new_id()?;
    let name = format!("s4-{id:032x}");
    let dir = std::env::temp_dir().join(&name);
    fs::create_dir(&dir).map_err(|e| format!("create fixture directory: {e}"))?;
    let path = dir.join("s4-test.txt");
    let result = (|| {
        File::create_new(dir.join(MARKER))?.write_all(marker(&name).as_bytes())?;
        File::create_new(&path)?.write_all(b"S4 disposable text fixture\n")
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(dir.join(MARKER));
        let _ = fs::remove_dir(&dir);
        return Err(format!("create fixture files: {e}"));
    }
    Ok(path)
}

#[cfg(windows)]
fn new_id() -> Result<u128, String> {
    unsafe { windows::Win32::System::Com::CoCreateGuid() }.map(|guid| guid.to_u128()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn new_id() -> Result<u128, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
    Ok((now << 32) ^ u128::from(std::process::id()) ^ (u128::from(SEQ.fetch_add(1, Ordering::Relaxed)) << 96))
}

impl Fixture {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let name = dir.file_name().and_then(|name| name.to_str()).ok_or("missing fixture directory name")?;
        let valid_name = name.strip_prefix("s4-").is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        if !valid_name || dir.parent() != Some(std::env::temp_dir().as_path()) {
            return Err("invoke needs a directory created by driver fixture directly under TEMP".into());
        }
        if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
            return Err("fixture directory must have an absolute path without traversal".into());
        }
        let mut pins = Vec::new();
        for ancestor in dir.ancestors().filter(|p| p.has_root()).collect::<Vec<_>>().into_iter().rev() {
            pins.push(checked_open(ancestor, true)?);
        }
        let resolved = fs::canonicalize(dir).map_err(|e| format!("resolve fixture directory: {e}"))?;
        let marker_file = checked_open(&dir.join(MARKER), false)?;
        let mut contents = Vec::new();
        (&marker_file).take(128).read_to_end(&mut contents).map_err(|e| format!("read fixture marker: {e}"))?;
        if contents != marker(name).as_bytes() {
            return Err("invalid S4 fixture marker".into());
        }
        pins.push(marker_file);
        Ok(Self {
            dir: dir.into(),
            resolved,
            _pins: pins,
        })
    }

    pub fn check(&self, path: &Path) -> Result<CheckedFile, String> {
        if path.parent() != Some(self.dir.as_path()) || !path.file_name().and_then(|name| name.to_str()).is_some_and(valid_file_name) {
            return Err("invoke runs only on a test file named s4-test* directly in the authorized fixture".into());
        }
        let pin = checked_open(path, false)?;
        let resolved = fs::canonicalize(path).map_err(|e| format!("resolve fixture file: {e}"))?;
        if resolved.parent() != Some(self.resolved.as_path()) || !resolved.file_name().and_then(|name| name.to_str()).is_some_and(valid_file_name) {
            return Err("resolved file is outside the authorized fixture or has a different name".into());
        }
        Ok(CheckedFile { path: path.into(), _pin: pin })
    }
}

fn valid_file_name(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with(PREFIX) && !name.ends_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl CheckedFile {
    pub fn allows(&self, verb: &str) -> bool {
        let extension = self.path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
        verb.eq_ignore_ascii_case("properties")
            || (verb.eq_ignore_ascii_case("open") && extension.eq_ignore_ascii_case("txt"))
            || (verb.eq_ignore_ascii_case("SevenZipZSTest") && ["zip", "7z"].iter().any(|ext| extension.eq_ignore_ascii_case(ext)))
    }
}

fn checked_open(path: &Path, directory: bool) -> Result<File, String> {
    // Check the name and the opened handle. On Windows, open the reparse point itself and
    // deny delete sharing so the verified component cannot be renamed during the call.
    let check = |meta: &Metadata| -> Result<(), String> {
        if reparse(meta) || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
            return Err("fixture path contains a reparse point or is not the expected file type".into());
        }
        Ok(())
    };
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("inspect fixture path: {e}"))?;
    check(&metadata)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(if directory { 3 } else { 1 }).custom_flags(0x0220_0000); // backup semantics + open reparse point
        if directory {
            options.access_mode(0x80); // FILE_READ_ATTRIBUTES
        }
    }
    let file = options.open(path).map_err(|e| format!("open fixture path: {e}"))?;
    check(&file.metadata().map_err(|e| format!("inspect opened fixture path: {e}"))?)?;
    if !directory && !single_link(&file)? {
        return Err("fixture file has more than one hard link".into());
    }
    Ok(file)
}

fn reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn single_link(file: &File) -> Result<bool, String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.map_err(|e| e.to_string())?;
    Ok(info.nNumberOfLinks == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marked_run_accepts_only_regular_direct_children_and_safe_verbs() {
        let path = create().unwrap();
        let dir = path.parent().unwrap();
        let other = create().unwrap();
        let other_dir = other.parent().unwrap();
        let unprefixed = dir.join("ordinary.txt");
        let subdir = dir.join("s4-test-directory");
        let link = dir.join("s4-test-hardlink.txt");
        fs::write(&unprefixed, "fixture").unwrap();
        fs::create_dir(&subdir).unwrap();
        {
            let fixture = Fixture::open(dir).unwrap();
            let file = fixture.check(&path).unwrap();
            assert!(file.allows("properties"));
            assert!(file.allows("OPEN"));
            for verb in ["delete", "rename", "share", "sendto", "SevenZipZSTest", ""] {
                assert!(!file.allows(verb), "accepted {verb}");
            }
            assert!(fixture.check(&other).is_err());
            assert!(fixture.check(&unprefixed).is_err());
            assert!(fixture.check(&subdir).is_err());
            assert!(fixture.check(&dir.join("s4-test-missing.txt")).is_err());
        }
        fs::hard_link(&path, &link).unwrap();
        assert!(Fixture::open(dir).unwrap().check(&link).is_err());
        fs::remove_file(&link).unwrap();
        fs::remove_file(dir.join(MARKER)).unwrap();
        assert!(Fixture::open(dir).is_err());
        fs::write(dir.join(MARKER), "unrecognized").unwrap();
        assert!(Fixture::open(dir).is_err());

        fs::remove_dir(&subdir).unwrap();
        fs::remove_file(&unprefixed).unwrap();
        for (file, parent) in [(&path, dir), (&other, other_dir)] {
            fs::remove_file(file).unwrap();
            fs::remove_file(parent.join(MARKER)).unwrap();
            fs::remove_dir(parent).unwrap();
        }
    }

    #[test]
    fn a_reparse_directory_is_rejected_even_when_a_directory_is_expected() {
        let path = create().unwrap();
        let dir = path.parent().unwrap();
        let link = dir.join("s4-test-junction");
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/j"])
            .arg(&link)
            .arg(dir)
            .output()
            .unwrap()
            .status
            .success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir, &link).unwrap();
        assert!(checked_open(&link, true).is_err());
        #[cfg(windows)]
        fs::remove_dir(&link).unwrap();
        #[cfg(unix)]
        fs::remove_file(&link).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_file(dir.join(MARKER)).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}

#[cfg(unix)]
fn single_link(file: &File) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata().map_err(|e| e.to_string())?.nlink() == 1)
}
