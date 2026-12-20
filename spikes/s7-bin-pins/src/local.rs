//! Sprawl's plain local directory/file pinning, reduced to the Recycle Bin callers.
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{
    GetDriveTypeW, GetFinalPathNameByHandleW, GetLongPathNameW, GETFINALPATHNAMEBYHANDLE_FLAGS,
}};

const FLAGS: u32 = 0x0200_0000 | 0x0020_0000 | 0x0010_0000;
const READ_DATA: u32 = 1;
const READ_ATTRIBUTES: u32 = 0x80;
const REPARSE_POINT: u32 = 0x400;

/// The drive letter is not local.
#[derive(Debug)]
struct NonLocalDrive;

impl std::fmt::Display for NonLocalDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The drive isn't a known local drive")
    }
}

impl std::error::Error for NonLocalDrive {}

pub fn lexical(path: &Path) -> io::Result<PathBuf> {
    lexical_with_drive_type(path, |root| unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) })
}

/// The same spelling checks with a supplied Windows drive-type query.
#[doc(hidden)]
pub fn lexical_with_drive_type(path: &Path, drive_type: impl FnOnce(&[u16; 4]) -> u32) -> io::Result<PathBuf> {
    let raw = path.to_str().ok_or_else(|| io::Error::other("The path isn't valid Unicode"))?;
    let raw = if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
            return Err(io::Error::other("Network and device paths aren't permitted here"));
        }
        rest
    } else { raw };
    if raw.starts_with(['\\', '/']) || raw.contains(['\0', '\r', '\n', '*', '?']) { return Err(io::Error::other("Network, device and wildcard paths aren't permitted here")); }
    let path = std::path::absolute(Path::new(raw))?;
    let s = path.to_str().ok_or_else(|| io::Error::other("The path isn't valid Unicode"))?;
    let b = s.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'\\' | b'/')
        || s[3..].contains(':') || path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(io::Error::other("A plain local drive path is required"));
    }
    let root = [b[0] as u16, b':' as u16, b'\\' as u16, 0];
    // A drive-letter query only; never probe a UNC or a mapped remote filesystem.
    let kind = drive_type(&root);
    if !matches!(kind, 2 | 3 | 5 | 6) { return Err(io::Error::other(NonLocalDrive)); }
    Ok(path)
}


pub fn final_path(file: &File) -> io::Result<PathBuf> {
    final_path_as(file, 0)
}

fn final_path_as(file: &File, flags: u32) -> io::Result<PathBuf> {
    let mut out = vec![0u16; 512];
    loop {
        let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut out, GETFINALPATHNAMEBYHANDLE_FLAGS(flags)) } as usize;
        if n == 0 { return Err(io::Error::last_os_error()); }
        if n < out.len() { return Ok(PathBuf::from(String::from_utf16_lossy(&out[..n]))); }
        if n > 32_768 { return Err(io::Error::other("The final path is too long")); }
        out.resize(n + 1, 0);
    }
}

pub fn same(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches('\\').replace('/', "\\").to_lowercase();
    key(a) == key(b)
}

#[derive(Debug)]
pub struct Directory {
    pub path: PathBuf,
    _handles: Vec<File>,
}


/// Open each ancestor as itself without delete sharing, from the drive downward.
pub fn directory(path: &Path) -> io::Result<Directory> {
    let path = lexical(path)?;
    let mut ancestors: Vec<PathBuf> = path.ancestors().map(Path::to_path_buf).collect();
    ancestors.reverse();
    let mut handles = Vec::new();
    for p in ancestors {
        let access = if p == path { READ_DATA | READ_ATTRIBUTES } else { READ_ATTRIBUTES };
        let h = OpenOptions::new().access_mode(access).share_mode(3).custom_flags(FLAGS).open(&p)?;
        let m = h.metadata()?;
        if !m.is_dir() || m.file_attributes() & (REPARSE_POINT | 0x1000 | 0x0004_0000 | 0x0040_0000) != 0 {
            return Err(io::Error::other("A bin folder or ancestor is a junction or reparse point"));
        }
        if !same(&final_path(&h)?, &canonical_root(&p)) {
            return Err(io::Error::other("The opened folder resolved elsewhere"));
        }
        handles.push(h);
    }
    Ok(Directory { path: canonical_root(&path), _handles: handles })
}

pub struct LocalFile {
    pub file: File,
    _parent: Directory,
}

/// A bounded plain local file, kept stable while it is read. No cloud recall or links.
pub fn file(path: &Path, max: u64) -> io::Result<LocalFile> {
    let path = lexical(path)?;
    let parent = directory(path.parent().ok_or_else(|| io::Error::other("No parent folder"))?)?;
    let file = std::fs::OpenOptions::new().read(true).share_mode(1).custom_flags(FLAGS).open(&path)?;
    let m = file.metadata()?;
    const CLOUD: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;
    if !m.is_file() || m.len() > max || m.file_attributes() & (REPARSE_POINT | CLOUD) != 0 {
        return Err(io::Error::other("Not a bounded plain local file"));
    }
    if !same(&final_path(&file)?, &canonical_root(&path)) { return Err(io::Error::other("The opened file resolved elsewhere")); }
    Ok(LocalFile { file, _parent: parent })
}


pub fn canonical_root(path: &Path) -> PathBuf {
    let s = root_spelling(path);
    long_name(&s).unwrap_or(s).into()
}

/// [`canonical_root`] without the long-name lookup (which may reach a server).
pub(crate) fn root_spelling(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.display().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix(r"\\.\")).filter(|r| {
        // only `\\?\C:\...`: a `\\?\Volume{guid}\` stays as it is (stripped it would be relative)
        let b = r.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    }) {
        rest.to_string()
    } else {
        s
    }
}

#[cfg(windows)]
fn long_name(s: &str) -> Option<String> {

    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    let mut buf = vec![0u16; 32_768];
    let n = unsafe { GetLongPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
}

