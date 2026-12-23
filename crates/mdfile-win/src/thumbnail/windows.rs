use super::{FileIdentity, Listed, guard};
use std::{
    fs::File,
    io::{self, Read},
    mem::{offset_of, size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr::{null, null_mut},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_ID_EXTD_DIR_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_NO_RECALL,
            FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FileFsDeviceInformation,
            FileIdExtdDirectoryInformation, NtCreateFile, NtQueryDirectoryFile,
            NtQueryVolumeInformationFile, RtlQueryThreadPlaceholderCompatibilityMode,
            RtlSetThreadPlaceholderCompatibilityMode,
        },
        System::SystemServices::{
            FILE_FS_DEVICE_INFORMATION, FILE_REMOTE_DEVICE, FILE_REMOTE_DEVICE_VSMB,
        },
    },
    Win32::{
        Foundation::{RtlNtStatusToDosError, UNICODE_STRING},
        Storage::FileSystem::*,
        System::{
            IO::IO_STATUS_BLOCK,
            Kernel::OBJ_DONT_REPARSE,
            Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
                THREAD_MODE_BACKGROUND_END,
            },
        },
    },
};

fn priority(mode: i32) -> io::Result<()> {
    // SAFETY: the pseudo-handle is valid only on this thread and never escapes.
    if unsafe { SetThreadPriority(GetCurrentThread(), mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn background<R>(job: impl FnOnce() -> R) -> io::Result<R> {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = priority(THREAD_MODE_BACKGROUND_END);
        }
    }
    priority(THREAD_MODE_BACKGROUND_BEGIN)?;
    let restore = Restore;
    let result = job();
    priority(THREAD_MODE_BACKGROUND_END)?;
    std::mem::forget(restore);
    Ok(result)
}

pub(super) fn exposed<R>(job: impl FnOnce() -> io::Result<R>) -> io::Result<R> {
    // SAFETY: both act on the calling thread's own mode and take no pointers.
    guard::exposed(
        |mode| unsafe { RtlSetThreadPlaceholderCompatibilityMode(mode) },
        || unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
        job,
    )
}

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn require(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(denied()) }
}

fn check(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn split(path: &[u16]) -> io::Result<(u16, &[u16])> {
    const SEP: u16 = b'\\' as u16;
    let path = path.strip_prefix(&[92, 92, 63, 92]).unwrap_or(path);
    let &[letter, 58, SEP, ref rest @ ..] = path else {
        return Err(denied());
    };
    let drive = u8::try_from(letter).map_err(|_| denied())?;
    require(drive.is_ascii_alphabetic())?;
    for part in rest.split(|&c| c == SEP) {
        require(
            (1..=255).contains(&part.len())
                && part != [46]
                && part != [46, 46]
                // No alternate streams, separators or NT directory search wildcards.
                && !part.iter().any(|c| matches!(c, 0..=31 | 34 | 42 | 47 | 58 | 60 | 62 | 63)),
        )?;
    }
    Ok((drive.to_ascii_uppercase() as u16, rest))
}

fn local_device(target: &[u16]) -> io::Result<()> {
    let prefix = r"\Device\HarddiskVolume";
    require(
        target.len() > prefix.len()
            && target[..prefix.len()]
                .iter()
                .copied()
                .eq(prefix.encode_utf16()),
    )?;
    require(target[prefix.len()..].iter().all(|c| (48..=57).contains(c)))
}

// Never open through a mutable DOS drive link. Only a direct disk volume
// mapping qualifies; redirectors, SUBST, and unknown device types fail closed.
fn root_name(drive: u16) -> io::Result<Vec<u16>> {
    let name = [drive, 58, 0];
    let mut buffer = [0u16; 512];
    // SAFETY: NUL-terminated drive name and a writable buffer counted in WCHARs.
    let n = unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut root = buffer[..n as usize]
        .split(|&c| c == 0)
        .next()
        .ok_or_else(denied)?
        .to_vec();
    local_device(&root)?;
    root.push(92);
    Ok(root)
}

fn status(code: i32) -> io::Result<()> {
    if code != 0 {
        // SAFETY: pure NTSTATUS conversion. Reject even informational statuses.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(code) } as i32,
        ));
    }
    Ok(())
}

fn unicode(name: &[u16]) -> io::Result<UNICODE_STRING> {
    let bytes = u16::try_from(size_of_val(name)).map_err(|_| denied())?;
    Ok(UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_ptr().cast_mut(),
    })
}

fn open(parent: Option<&File>, name: &[u16], directory: bool) -> io::Result<File> {
    let string = unicode(name)?;
    let attr = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.map_or(null_mut(), AsRawHandle::as_raw_handle),
        ObjectName: &string,
        Attributes: OBJ_DONT_REPARSE as u32,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let (access, kind) = if directory {
        // FILE_DIRECTORY_FILE rejects FILE_OPEN_NO_RECALL. Check directory
        // type on the handle before using it as a parent instead.
        (FILE_LIST_DIRECTORY | FILE_TRAVERSE, 0)
    } else {
        (FILE_READ_DATA, FILE_NON_DIRECTORY_FILE)
    };
    let mut handle = null_mut();
    // SAFETY: synchronous open; parent, counted input name, attributes and output
    // storage are live through the call. Only FILE_OPEN, never creation.
    unsafe {
        let mut ios: IO_STATUS_BLOCK = zeroed();
        status(NtCreateFile(
            &mut handle,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attr,
            &mut ios,
            null(),
            0,
            // The user comes first: nobody may fail to save, rename or delete
            // because of a picture. Changes are caught by comparing instead;
            // a writer that keeps the file open may show only when it closes.
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            kind | FILE_OPEN_NO_RECALL | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        ))?;
        // The newly owned handle closes exactly once, including on rejection.
        Ok(File::from_raw_handle(handle))
    }
}

fn local_disk(file: &File) -> io::Result<()> {
    // SAFETY: synchronous handle; class and output buffer have matching layout.
    unsafe {
        let mut ios: IO_STATUS_BLOCK = zeroed();
        let mut info: FILE_FS_DEVICE_INFORMATION = zeroed();
        status(NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut ios,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            FileFsDeviceInformation,
        ))?;
        require(
            ios.Information == size_of_val(&info)
                && info.DeviceType == FILE_DEVICE_DISK
                && info.Characteristics & (FILE_REMOTE_DEVICE | FILE_REMOTE_DEVICE_VSMB) == 0,
        )
    }
}

fn attributes(bits: u32, directory: bool) -> io::Result<()> {
    const UNSAFE: u32 = FILE_ATTRIBUTE_DEVICE
        | FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_UNPINNED
        | FILE_ATTRIBUTE_PINNED
        | FILE_ATTRIBUTE_VIRTUAL;
    require(bits != 0 && bits & UNSAFE == 0 && (bits & FILE_ATTRIBUTE_DIRECTORY != 0) == directory)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Stamp {
    size: i64,
    modified: i64,
    created: i64,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Identity {
    volume: u64,
    id: [u8; 16],
    bits: u32,
    change: i64,
    stamp: Stamp,
}

fn inspect(file: &File, directory: bool) -> io::Result<Identity> {
    local_disk(file)?;
    // SAFETY: all three Win32 structs contain plain integers. Each class is
    // paired with its exact output type, initialized and checked before use.
    unsafe {
        let mut basic: FILE_BASIC_INFO = zeroed();
        let mut id: FILE_ID_INFO = zeroed();
        let mut standard: FILE_STANDARD_INFO = zeroed();
        for (class, ptr, len) in [
            (FileBasicInfo, (&raw mut basic).cast(), size_of_val(&basic)),
            (FileIdInfo, (&raw mut id).cast(), size_of_val(&id)),
            (
                FileStandardInfo,
                (&raw mut standard).cast(),
                size_of_val(&standard),
            ),
        ] {
            if GetFileInformationByHandleEx(file.as_raw_handle(), class, ptr, len as u32) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        attributes(basic.FileAttributes, directory)?;
        require(
            standard.DeletePending == 0
                && (standard.Directory != 0) == directory
                && id.VolumeSerialNumber != 0
                && id.FileId.Identifier != [0; 16],
        )?;
        Ok(Identity {
            volume: id.VolumeSerialNumber,
            id: id.FileId.Identifier,
            bits: basic.FileAttributes,
            change: basic.ChangeTime,
            stamp: Stamp {
                size: standard.EndOfFile,
                modified: basic.LastWriteTime,
                created: basic.CreationTime,
            },
        })
    }
}

// Check the entry *before* opening the child. Each parent is a fresh handle
// used for just one exact query (Windows remembers its first search filter).
// Returns the name as it is on disk. A folder may be asked for in another case
// or by its short name, as the address bar allows; the ID binds it either way.
fn lookup(
    parent: &File,
    name: &[u16],
    directory: bool,
) -> io::Result<(FILE_ID_EXTD_DIR_INFORMATION, Vec<u16>)> {
    let string = unicode(name)?;
    let mut buffer = [0u64; 96];
    // SAFETY: aligned storage for the header and 255 UTF-16 units. Synchronous
    // directory handle, no callback, counted input lives throughout the call.
    unsafe {
        let mut ios: IO_STATUS_BLOCK = zeroed();
        status(NtQueryDirectoryFile(
            parent.as_raw_handle(),
            null_mut(),
            None,
            null(),
            &mut ios,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            FileIdExtdDirectoryInformation,
            1,
            &string,
            1,
        ))?;
        let offset = offset_of!(FILE_ID_EXTD_DIR_INFORMATION, FileName);
        require(ios.Information > offset && ios.Information <= size_of_val(&buffer))?;
        let entry = buffer
            .as_ptr()
            .cast::<FILE_ID_EXTD_DIR_INFORMATION>()
            .read();
        attributes(entry.FileAttributes, directory)?;
        let bytes = entry.FileNameLength as usize;
        require(
            entry.ReparsePointTag == 0
                && bytes > 0
                && bytes.is_multiple_of(2)
                && offset + bytes <= ios.Information,
        )?;
        let actual = std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
            bytes / 2,
        );
        require((directory || actual == name) && entry.FileId.Identifier != [0; 16])?;
        Ok((entry, actual.to_vec()))
    }
}

fn ticks(time: Option<SystemTime>) -> io::Result<i64> {
    let epoch = UNIX_EPOCH - Duration::from_secs(11_644_473_600);
    let ns = time
        .ok_or_else(denied)?
        .duration_since(epoch)
        .map_err(|_| denied())?
        .as_nanos();
    require(ns > 0 && ns % 100 == 0)?;
    i64::try_from(ns / 100).map_err(|_| denied())
}

fn scan_ticks(time: SystemTime) -> io::Result<i64> {
    let epoch = UNIX_EPOCH - Duration::from_secs(11_644_473_600);
    let ns = time.duration_since(epoch).map_err(|_| denied())?.as_nanos();
    i64::try_from(ns / 100).map_err(|_| denied())
}

fn verify_opened(
    opened: Identity,
    volume: u64,
    entry_id: [u8; 16],
    leaf: Option<(Stamp, i64)>,
) -> io::Result<()> {
    require(opened.volume == volume && opened.id == entry_id)?;
    if let Some((expected, change)) = leaf {
        require(opened.stamp == expected && opened.change > 0 && opened.change == change)?;
    }
    Ok(())
}

/// The listed file's own directory record, with every ancestor held open.
struct Found {
    drive: u16,
    root: Vec<u16>,
    volume: u64,
    parents: Vec<File>,
    name: Vec<u16>,
    stamp: Stamp,
    entry: FILE_ID_EXTD_DIR_INFORMATION,
}

impl Found {
    fn check_parents(&self, cancelled: &impl Fn() -> bool) -> io::Result<()> {
        for parent in &self.parents {
            check(cancelled)?;
            require(inspect(parent, true)?.volume == self.volume)?;
        }
        require(root_name(self.drive)? == self.root)
    }

    fn identity(&self) -> FileIdentity {
        FileIdentity {
            volume: self.volume,
            id: self.entry.FileId.Identifier,
            change: self.entry.ChangeTime,
        }
    }
}

fn find(file: &Listed<'_>, cancelled: &impl Fn() -> bool) -> io::Result<Found> {
    check(cancelled)?;
    let stamp = Stamp {
        size: i64::try_from(file.size).map_err(|_| denied())?,
        modified: ticks(file.modified)?,
        created: ticks(file.created)?,
    };
    let wide: Vec<_> = file.path.as_os_str().encode_wide().take(32768).collect();
    require(wide.len() < 32768)?;
    let (drive, rest) = split(&wide)?;
    let root = root_name(drive)?;
    let root_file = open(None, &root, true)?;
    let volume = inspect(&root_file, true)?.volume;
    let mut parents = vec![root_file];
    let mut parts = rest.split(|&c| c == 92).peekable();
    while let Some(name) = parts.next() {
        check(cancelled)?;
        let directory = parts.peek().is_some();
        require(!directory || parents.len() < 256)?;
        let parent = parents.last().ok_or_else(denied)?;
        require(inspect(parent, true)?.volume == volume)?;
        let (entry, name) = lookup(parent, name, directory)?;
        if !directory {
            require(
                stamp
                    == Stamp {
                        size: entry.EndOfFile,
                        modified: entry.LastWriteTime,
                        created: entry.CreationTime,
                    },
            )?;
        }
        check(cancelled)?;
        require(inspect(parent, true)?.volume == volume)?;
        if !directory {
            return Ok(Found {
                drive,
                root,
                volume,
                parents,
                name,
                stamp,
                entry,
            });
        }
        let child = open(Some(parent), &name, true)?;
        let opened = inspect(&child, true)?;
        verify_opened(opened, volume, entry.FileId.Identifier, None)?;
        parents.push(child);
    }
    Err(denied())
}

pub(super) fn read(
    file: &Listed<'_>,
    max_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> io::Result<(Vec<u8>, FileIdentity)> {
    let len = usize::try_from(file.size).map_err(|_| denied())?;
    require(len > 0 && len <= max_bytes)?;
    let found = find(file, &cancelled)?;
    // Equal size and dates do not prove that this is the listed file. Its
    // last change predating the scan does, short of a swapped parent folder.
    require(guard::settled(
        found.entry.ChangeTime,
        scan_ticks(file.scanned)?,
    ))?;
    let mut leaf = open(found.parents.last(), &found.name, false)?;
    let before = inspect(&leaf, false)?;
    let id = found.identity();
    verify_opened(before, id.volume, id.id, Some((found.stamp, id.change)))?;
    found.check_parents(&cancelled)?;
    let bytes = read_checked(&mut leaf, len, before, &cancelled, |f| inspect(f, false))?;
    found.check_parents(&cancelled)?;
    check(&cancelled)?;
    Ok((bytes, id))
}

pub(super) fn recheck(
    file: &Listed<'_>,
    was: &FileIdentity,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    let found = find(file, &cancelled)?;
    require(was.change > 0 && found.identity() == *was)?;
    found.check_parents(&cancelled)?;
    check(&cancelled)
}

const CHUNK: usize = 64 * 1024;

fn read_checked<F: Read>(
    file: &mut F,
    len: usize,
    before: Identity,
    cancelled: &impl Fn() -> bool,
    mut current: impl FnMut(&F) -> io::Result<Identity>,
) -> io::Result<Vec<u8>> {
    check(cancelled)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(io::Error::other)?;
    bytes.resize(len, 0);
    for chunk in bytes.chunks_mut(CHUNK) {
        check(cancelled)?;
        require(current(file)? == before)?;
        file.read_exact(chunk)?;
    }
    check(cancelled)?;
    require(current(file)? == before)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
