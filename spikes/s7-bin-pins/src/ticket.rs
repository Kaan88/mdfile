//! A delete receipt comes from the writer or the shell callback, never a bin search.
use std::fmt::Write;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::windows::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
use std::path::{Path, PathBuf};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{FileDispositionInfoEx, SetFileInformationByHandle},
};

use crate::{direct, local, recycle, Result};

pub(crate) fn record_name(payload: &str) -> Option<String> {
    let (prefix, suffix) = payload.get(..2).zip(payload.get(2..))?;
    if !prefix.eq_ignore_ascii_case("$R")
        || suffix.is_empty()
        || suffix.contains(['\\', '/', ':', '\t', '\n', '\r'])
    {
        return None;
    }
    Some(format!("$I{suffix}"))
}

pub(crate) fn print(record: &str, payload: &str, bytes: &[u8]) {
    let mut hex = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        write!(hex, "{byte:02x}").expect("writing to String cannot fail");
    }
    println!("ticket\t{record}\t{payload}\t{hex}");
}

pub(crate) fn from_callback(original: &Path, payload: &Path) -> Result<()> {
    let bin = bin_path(original)?;
    let parent = payload.parent().ok_or("callback item has no filesystem parent")?;
    if !local::same(parent, &bin) {
        return Err("callback item is outside the expected per-user bin".into());
    }
    let payload_name = payload.file_name().and_then(|s| s.to_str()).ok_or("invalid payload name")?;
    let record = record_name(payload_name).ok_or("callback item is not a $R payload")?;
    let mut bytes = Vec::new();
    local::file(&bin.join(&record), 128 * 1024)?.file.read_to_end(&mut bytes)?;
    print(&record, payload_name, &bytes);
    Ok(())
}

fn bin_path(original: &Path) -> Result<PathBuf> {
    let drive = original.ancestors().last().ok_or("fixture has no drive")?;
    let sid = recycle::account_sid().ok_or("unknown account SID")?;
    Ok(drive.join("$Recycle.Bin").join(sid))
}

fn original_matches(bytes: &[u8], original: &Path) -> bool {
    let start = match bytes.get(..8) {
        Some(version) if version == 1u64.to_le_bytes() => 24,
        Some(version) if version == 2u64.to_le_bytes() => 28,
        _ => return false,
    };
    let Some(encoded) = bytes.get(start..) else { return false };
    if !encoded.len().is_multiple_of(2) {
        return false;
    }
    let path: Vec<u16> = encoded.chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    let plain = path.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&path);
    original.as_os_str().encode_wide().eq(plain.iter().copied())
}

fn receipt_bytes(original: &Path, hex: &str) -> Result<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || hex.len() > 256 * 1024 {
        return Err("invalid receipt length".into());
    }
    let expected: Vec<u8> = hex.as_bytes().chunks(2)
        .map(|chunk| u8::from_str_radix(std::str::from_utf8(chunk).unwrap_or(""), 16))
        .collect::<std::result::Result<_, _>>()?;
    if !original_matches(&expected, original) {
        return Err("receipt does not describe this fixture".into());
    }
    Ok(expected)
}

fn payload_paths(bin: &Path, requested: &Path, payload: &str) -> Result<(PathBuf, PathBuf)> {
    let record = record_name(payload).ok_or("invalid $R name")?;
    // Match the namespace of the spike's file and directory receipts.
    let suffix = &payload[2..];
    let stem = if suffix.get(6..).is_some_and(|ext| ext.eq_ignore_ascii_case(".txt")) {
        &suffix[..6]
    } else {
        suffix
    };
    if stem.len() != 6 || !stem.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("invalid spike $R name".into());
    }
    let resolved = bin.join(payload);
    if !requested.as_os_str().eq_ignore_ascii_case(resolved.as_os_str()) {
        return Err("requested path is not the receipt's exact per-user $R path".into());
    }
    Ok((resolved, bin.join(record)))
}

pub(crate) fn payload_identity(original: &Path, requested: &Path, payload: &str, hex: &str) -> Result<()> {
    let expected = receipt_bytes(original, hex)?;
    let root = bin_path(original)?;
    let (payload_path, record_path) = payload_paths(&root, requested, payload)?;
    let bin = local::directory(&root)?;
    let mut record = local::file(&record_path, expected.len() as u64)?;
    let mut actual = Vec::new();
    record.file.read_to_end(&mut actual)?;
    if actual != expected {
        return Err("record changed after deletion".into());
    }

    let file = direct::open_identity(&payload_path)?;
    if file.metadata()?.file_attributes() & 0x400 != 0 {
        return Err("payload is a reparse point".into());
    }
    if !local::same(&local::final_path(&file)?, &bin.path.join(payload)) {
        return Err("opened payload resolved outside the receipt".into());
    }
    direct::print_identity(&file)
}

pub(crate) fn remove_orphan(original: &Path, payload: &str, hex: &str) -> Result<()> {
    let name = record_name(payload).ok_or("invalid $R name")?;
    let expected = receipt_bytes(original, hex)?;

    let bin = local::directory(&bin_path(original)?)?;
    let path = bin.path.join(name);
    let mut record = OpenOptions::new()
        .access_mode(0x8000_0000 | 0x0001_0000) // GENERIC_READ | DELETE
        .share_mode(0)
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(&path)?;
    if !local::same(&local::final_path(&record)?, &path) {
        return Err("record resolved outside the pinned bin".into());
    }
    if record.metadata()?.file_attributes() & 0x400 != 0 {
        return Err("record is a reparse point".into());
    }
    let mut actual = Vec::new();
    (&mut record).take(expected.len() as u64 + 1).read_to_end(&mut actual)?;
    if actual != expected {
        return Err("record changed after deletion".into());
    }
    match fs::symlink_metadata(bin.path.join(payload)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(_) => return Err("record still has a payload".into()),
    }
    let flags: u32 = 0x1 | 0x2;
    unsafe {
        SetFileInformationByHandle(HANDLE(record.as_raw_handle()), FileDispositionInfoEx,
            (&flags as *const u32).cast(), 4)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{original_matches, payload_paths, record_name};
    use std::path::Path;

    #[test]
    fn callback_names_cannot_escape_the_user_bin() {
        assert_eq!(record_name("$r123456.txt").as_deref(), Some("$I123456.txt"));
        for name in ["$R", "$I123456.txt", "$R..\\outside", "$Rname:stream", "$Rfoo\tbar"] {
            assert_eq!(record_name(name), None, "{name}");
        }
    }

    #[test]
    fn cleanup_receipt_must_describe_the_exact_fixture() {
        let plain = Path::new(r"D:\s7-spike\s7-test-雪.txt");
        let extended = Path::new(r"\\?\D:\s7-spike\s7-test-雪.txt");
        assert!(original_matches(&crate::recycle::record(extended, 16, 17), plain));
        assert!(!original_matches(&crate::recycle::record(plain, 16, 17), Path::new(r"D:\s7-spike\s7-test-other.txt")));
        assert!(!original_matches(&[0; 9], plain));
    }

    #[test]
    fn receipt_identity_selects_the_exact_payload_and_paired_record() {
        let bin = Path::new(r"D:\$Recycle.Bin\S-1-5-21-1");
        for payload in ["$RA12345.txt", "$RABCDEF"] {
            let requested = bin.join(payload.to_ascii_lowercase());
            let (path, record) = payload_paths(bin, &requested, payload).unwrap();
            assert_eq!(path, bin.join(payload));
            assert_eq!(record, bin.join(format!("$I{}", &payload[2..])));
        }
    }

    #[test]
    fn receipt_identity_rejects_paths_outside_the_exact_receipt() {
        let bin = Path::new(r"D:\$Recycle.Bin\S-1-5-21-1");
        let payload = "$RA12345.txt";
        for path in [
            r"D:\$Recycle.Bin\S-1-5-21-1\$RB12345.txt",
            r"D:\$Recycle.Bin\S-1-5-21-1\$IA12345.txt",
            r"D:\$Recycle.Bin\S-1-5-21-2\$RA12345.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1\$RA12345.txt",
            r"D:\s7-spike\$RA12345.txt",
            r"D:\$Recycle.Bin\S-1-5-21-1\sub\..\$RA12345.txt",
            r"D:\$Recycle.Bin\S-1-5-21-1\$RA12345.txt:stream",
        ] {
            assert!(payload_paths(bin, Path::new(path), payload).is_err(), "{path}");
        }
        for name in ["$R123", "$R..\\file", "$RA12345.txt:stream"] {
            assert!(payload_paths(bin, &bin.join(name), name).is_err(), "{name}");
        }
    }
}
