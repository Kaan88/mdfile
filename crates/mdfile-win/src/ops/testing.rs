//! Real fixtures shared by the adapter's own tests and the equivalence suite: folders
//! under the temp directory, with fixed dates, attributes, streams and links.

use super::WinFs;
use mdfile_core::ops::Fs;
use std::fs::{FileTimes, OpenOptions};
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_WRITE_ATTRIBUTES, SetFileAttributesW,
};

/// A folder of our own that goes away with the test, however that ends.
pub(in crate::ops) struct Root {
    pub path: PathBuf,
}

impl Root {
    pub fn new(parent: &Path, tag: &str) -> Self {
        let path = parent.join(format!("mdfile_win_t3_eq_{}_{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|error| panic!("creating {}: {error}", path.display()));
        // The name Windows gives it: a runner's temp path has a short one in it.
        let path = WinFs::new().final_path(&path).expect("the fixture's path");
        Root { path }
    }

    pub fn temp(tag: &str) -> Self {
        Root::new(&std::env::temp_dir(), tag)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(in crate::ops) fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Fixed dates and attributes, so every fixture is the same one.
pub(in crate::ops) fn settle(path: &Path, seconds: u64, attributes: u32) {
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .and_then(|file| {
            file.set_times(
                FileTimes::new()
                    .set_created(at(seconds))
                    .set_modified(at(seconds + 1_000)),
            )
        })
        .unwrap_or_else(|error| panic!("dating {}: {error}", path.display()));
    if attributes != 0 {
        // SAFETY: a NUL-terminated path and a plain attribute mask.
        let done = unsafe { SetFileAttributesW(wide(path).as_ptr(), attributes) };
        assert!(done != 0, "attributes of {}", path.display());
    }
}

/// The fake's source tree, on the disk.
pub(in crate::ops) fn seed_source_tree(src: &Path) {
    std::fs::create_dir_all(src.join("sub/deep")).expect("seed the source folders");
    std::fs::create_dir_all(src.join("empty")).expect("seed the empty folder");
    std::fs::create_dir_all(src.join("again")).expect("seed the folder of taken names");
    for (file, bytes) in [
        ("f1.txt", "alpha"),
        ("f2.txt", "beta"),
        ("sub/s1.txt", "gamma"),
        ("sub/deep/d1.txt", "delta"),
        ("again/f1.txt", "second"),
        ("again/sentinel.txt", "unwanted"),
    ] {
        std::fs::write(src.join(file), bytes).expect("seed a file");
    }
    std::fs::write(src.join("f2.txt:extra"), b"alt").expect("seed a stream");
    std::fs::write(src.join("sub/deep/d1.txt:note"), b"nested").expect("seed a stream");
    for (path, seconds, attributes) in [
        ("f1.txt", 1_600_000_000, 0),
        ("f2.txt", 1_600_100_000, 0),
        ("sub/s1.txt", 1_600_200_000, FILE_ATTRIBUTE_READONLY),
        ("sub/deep/d1.txt", 1_600_300_000, 0),
        ("sub/deep", 1_600_400_000, FILE_ATTRIBUTE_READONLY),
        ("sub", 1_600_500_000, FILE_ATTRIBUTE_HIDDEN),
        ("empty", 1_600_600_000, 0),
        ("again/f1.txt", 1_600_610_000, 0),
        ("again/sentinel.txt", 1_600_620_000, 0),
        ("again", 1_600_630_000, 0),
    ] {
        settle(&src.join(path), seconds, attributes);
    }
}

/// A junction, which any account may create, unlike a symbolic link.
pub(in crate::ops) fn junction(link: &Path, target: &Path) {
    // `mklink` takes a forward slash for a switch.
    let native = |path: &Path| path.components().collect::<PathBuf>();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(native(link))
        .arg(native(target))
        .output()
        .expect("running mklink");
    assert!(
        made.status.success(),
        "mklink /J {}: {}",
        link.display(),
        String::from_utf8_lossy(&made.stderr)
    );
}
