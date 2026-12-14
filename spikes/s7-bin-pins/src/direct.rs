//! Adapted from Sprawl's clean.rs, see README.md for provenance.

use crate::{local, recycle, ticket, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfoEx, FileRenameInfo, GetFileInformationByHandle,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
};

pub(crate) fn identity(path: &Path) -> Result<()> {
    print_identity(&open_identity(path)?)
}

pub(crate) fn open_identity(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(0x80) // FILE_READ_ATTRIBUTES
        .share_mode(7)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)
}

pub(crate) fn print_identity(file: &File) -> Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle(file), &mut info)? };
    println!("volume={:08X} id={:08X}{:08X} links={}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow, info.nNumberOfLinks);
    Ok(())
}

fn tree_bytes(path: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    use std::os::windows::fs::MetadataExt;
    if meta.file_attributes() & 0x400 != 0 {
        return Err(io::Error::other("unexpected fixture reparse point"));
    }
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    fs::read_dir(path)?.try_fold(0u64, |total, entry| {
        Ok(total.saturating_add(tree_bytes(&entry?.path())?))
    })
}

pub(crate) fn recycle(original: &Path) -> Result<()> {
    let bin = recycle::bin_for(original)?;
    let bytes = tree_bytes(original)?;
    if bytes > bin.room {
        return Err("fixture exceeds available bin quota".into());
    }

    // Same access/share and flags as clean.rs win::open/open_with.
    let file = OpenOptions::new()
        .access_mode(0x0001_0000 | 0x80 | 0x100 | 0x0010_0000)
        .share_mode(3)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(original)
        .map_err(|error| format!("open source: {error}"))?;
    let resolved = local::final_path(&file)?;
    if !local::same(&resolved, original) {
        return Err("source handle resolved outside the fixture".into());
    }

    static SEED: AtomicU64 = AtomicU64::new(0);
    let now = filetime(SystemTime::now());
    for _ in 0..8 {
        let seed = (now as u64)
            .wrapping_add(SEED.fetch_add(0x1_0001, Ordering::Relaxed))
            .wrapping_add(std::process::id() as u64);
        let (r, i) = recycle::names(original, seed);
        let payload = bin.path().join(&r);
        // A surviving $R without its $I still owns the name.
        match fs::symlink_metadata(&payload) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("check $R collision: {error}").into()),
        }
        let mut record_file = match OpenOptions::new()
            .write(true)
            .access_mode(0x4000_0000 | 0x0001_0000)
            .share_mode(0)
            .create_new(true)
            .open(bin.path().join(&i))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("create $I: {error}").into()),
        };
        let record = recycle::record(original, bytes, now);
        if let Err(error) = record_file.write_all(&record)
            .and_then(|_| record_file.sync_all())
        {
            return Err(rollback(&record_file, "write $I", error));
        }
        // No replace. A concurrent $R collision after the check rolls back only our $I.
        if let Err(error) = rename(&file, &payload) {
            return Err(rollback(&record_file, "rename source to $R", error));
        }
        ticket::print(&i, &r, &record);
        return Ok(());
    }
    Err("no free name in the Recycle Bin".into())
}

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

fn rollback(record: &File, stage: &str, failure: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    let flags: u32 = 0x1 | 0x2 | 0x10;
    match unsafe {
        SetFileInformationByHandle(handle(record), FileDispositionInfoEx, (&flags as *const u32).cast(), 4)
    } {
        Ok(()) => format!("{stage}: {failure}").into(),
        Err(error) => format!("{stage}: {failure}; $I rollback: {error}").into(),
    }
}

fn rename(file: &File, to: &Path) -> io::Result<()> {
    let name: Vec<u16> = std::ffi::OsStr::new(&format!(r"\??\{}", to.display())).encode_wide().collect();
    let head = 8 + std::mem::size_of::<usize>() + 4;
    let size = head + name.len() * 2 + 2;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let bytes: &mut [u8] = unsafe {
        std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), buf.len() * 8)
    };
    // ReplaceIfExists stays zero, RootDirectory null.
    bytes[8 + std::mem::size_of::<usize>()..head].copy_from_slice(&((name.len() * 2) as u32).to_le_bytes());
    for (k, c) in name.iter().enumerate() {
        bytes[head + 2 * k..head + 2 * k + 2].copy_from_slice(&c.to_le_bytes());
    }
    unsafe { SetFileInformationByHandle(handle(file), FileRenameInfo, buf.as_ptr().cast(), size as u32) }
        .map_err(|_| io::Error::last_os_error())
}

fn filetime(t: SystemTime) -> i64 {
    const UNIX_AT: i64 = 116_444_736_000_000_000;
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => UNIX_AT + (d.as_nanos() / 100) as i64,
        Err(e) => UNIX_AT - (e.duration().as_nanos() / 100) as i64,
    }
}
