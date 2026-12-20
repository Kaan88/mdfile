use s5_service::{
    journal,
    win::{Handle, fixed_ntfs_volumes},
};
use std::collections::BTreeSet;
use std::io;
use std::time::Instant;
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};
use windows_sys::Win32::System::Ioctl::FSCTL_READ_UNPRIVILEGED_USN_JOURNAL;

fn main() -> io::Result<()> {
    let volumes = fixed_ntfs_volumes()?;
    if volumes.is_empty() {
        return Err(io::Error::other("no fixed NTFS volumes found"));
    }
    for volume in volumes {
        println!("{}", volume.root);
        let mut cases = vec![
            ("volume GUID, access 0", volume.device().to_owned(), 0, 0),
            (
                "volume GUID, GENERIC_READ",
                volume.device().to_owned(),
                GENERIC_READ,
                0,
            ),
            (
                "directory, access 0",
                volume.root.clone(),
                0,
                FILE_FLAG_BACKUP_SEMANTICS,
            ),
            (
                "directory, READ_ATTRIBUTES",
                volume.root.clone(),
                FILE_READ_ATTRIBUTES,
                FILE_FLAG_BACKUP_SEMANTICS,
            ),
            (
                "directory, GENERIC_READ",
                volume.root.clone(),
                GENERIC_READ,
                FILE_FLAG_BACKUP_SEMANTICS,
            ),
        ];
        if volume.root.as_bytes().get(1) == Some(&b':') {
            let dos = format!(r"\\.\{}", volume.root.trim_end_matches('\\'));
            cases.insert(
                2,
                ("volume letter, GENERIC_READ", dos.clone(), GENERIC_READ, 0),
            );
            cases.insert(2, ("volume letter, access 0", dos, 0, 0));
        }
        let mut handles = Vec::new();
        let mut saved = None;
        for (label, path, access, flags) in &cases {
            print!("  {label}: ");
            let handle = match Handle::open(path, *access, *flags) {
                Ok(handle) => handle,
                Err(error) => {
                    println!("open: {error}");
                    continue;
                }
            };
            match journal::query(&handle) {
                Ok(journal) => {
                    println!("query: {journal:?}");
                    saved = Some(journal);
                }
                Err(error) => println!("query: {error}"),
            }
            handles.push((label, path, access, flags, handle));
        }
        for (label, path, access, flags, handle) in handles {
            if label.starts_with("volume") {
                match journal::enumerate(&handle) {
                    Ok((next, rows)) => println!("  {label}, ENUM: {next}, {} rows", rows.len()),
                    Err(error) => println!("  {label}, ENUM: {error}"),
                }
            }
            let Some(saved) = saved else {
                println!("  {label}, READ_UNPRIVILEGED: no journal ID available");
                continue;
            };
            let start = saved
                .first
                .max(saved.lowest_valid)
                .max(saved.next - (256 * 1024));
            // The journal API permits a cursor inside a record; use the retained FirstUsn if
            // needed to report what this driver does with a known record boundary.
            let mut buffer = vec![0; 256 * 1024];
            let read = |h, from, buf: &mut [u8]| {
                journal::read(
                    h,
                    FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                    saved.id,
                    from,
                    u32::MAX,
                    buf,
                )
            };
            let (start, first) = match read(&handle, start, &mut buffer) {
                Err(e) if e.raw_os_error() == Some(87) => {
                    let first = saved.first.max(saved.lowest_valid);
                    (first, read(&handle, first, &mut buffer))
                }
                result => (start, result),
            };
            let (next, rows) = match first {
                Ok(value) => value,
                Err(error) => {
                    println!("  {label}, READ_UNPRIVILEGED: {error}");
                    continue;
                }
            };
            let versions: BTreeSet<_> = rows.iter().map(|row| row.version).collect();
            let reasons = rows.iter().fold(0, |mask, row| mask | row.reason);
            println!(
                "  {label}, READ_UNPRIVILEGED: {start} -> {next}, {} records, versions {versions:?}, names {}, nonzero FRN {}, nonzero parent {}, IDs above 64 bits {}, reason mask {reasons:#x}",
                rows.len(),
                rows.iter().filter(|row| !row.name.is_empty()).count(),
                rows.iter().filter(|row| row.file != 0).count(),
                rows.iter().filter(|row| row.parent != 0).count(),
                rows.iter()
                    .filter(
                        |row| row.file > u128::from(u64::MAX) || row.parent > u128::from(u64::MAX)
                    )
                    .count()
            );
            let reopened = Handle::open(path, *access, *flags)?;
            let clock = Instant::now();
            match read(&reopened, start, &mut buffer) {
                Ok((_, again)) => {
                    let ms = clock.elapsed().as_secs_f64() * 1000.0;
                    println!(
                        "    reopen/replay: {}, read/decode {ms:.3} ms, continue from returned cursor: {:?}",
                        if rows.is_empty() {
                            "no records to compare"
                        } else if again.starts_with(&rows) {
                            "same record prefix"
                        } else {
                            "different record prefix"
                        },
                        read(&reopened, next, &mut buffer)
                            .map(|(cursor, rows)| (cursor, rows.len()))
                    );
                }
                Err(error) => println!("    reopen/replay: {error}"),
            }
        }
    }
    Ok(())
}
