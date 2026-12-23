//! The read surface of the real Windows adapter: `stat`, `read_dir`,
//! `volume` and `fingerprint` — the calls planning, execution rechecks and
//! verification make (PLAN §5.4), with §5.6's BCrypt SHA-256 fingerprints.
//!
//! # Links
//!
//! `stat` answers for a link itself, `read_dir` and `fingerprint` refuse one, and
//! `volume` and `final_path` follow it: a write into a mount point lands on the
//! volume mounted there. Data handles are opened normally and then compared with
//! what the name itself is ([`refuse_followed_link`]), because reading through
//! `FILE_FLAG_OPEN_REPARSE_POINT` can show a filter driver's raw file instead of
//! its content.
//!
//! # Paths
//!
//! Absolute paths go to Windows in their verbatim form ([`to_wide`]), so names
//! longer than 260 characters, names ending in a dot or a space and names like
//! `aux.txt` mean the file they name and never a neighbour.
//!
//! # Honest gaps (task 3's read surface)
//!
//! - `read_dir` entries carry no alternate-stream data: `FILE_ID_EXTD_DIR_INFO`
//!   cannot report it. `stat` does, and the planner asks it where the destination
//!   would drop streams. A volume that fails to answer reads as "may have streams".
//! - Fingerprints are BCrypt SHA-256 (§5.6), deliberately a different format
//!   from the fake's FNV test digest; they are only ever compared against
//!   fingerprints the same implementation produced (the engine's invariant).
//! - `case_sensitive_dirs` is reported `false` on every volume: per-directory
//!   WSL sensitivity is a later refinement, recorded here until it lands.
//! - Identities come from `FileIdInfo` (self) and `FILE_ID_EXTD_DIR_INFO`
//!   (children, with the volume serial from the same directory handle). Where
//!   a volume refuses the query (some network paths) the identity is `None`
//!   and `volume()` reports `identity_comparable == false`, so the planner
//!   refuses moves away from it (PLAN §5.4). Such a volume may not list ids either
//!   (FAT32, exFAT); its folders are then listed with the class every volume has.
//! - Names are UTF-16. One with an unpaired surrogate has no UTF-8 form; it is listed
//!   with a name that resembles it, marked so, and the planner refuses it.
//! - Tests run on the local machine's temp volume, plus a second and a FAT volume
//!   where `MDFILE_TEST_SECOND_VOLUME` and `MDFILE_TEST_FAT_VOLUME` name one. SMB
//!   and USB are task 9's real-filesystem acceptance.
//!
//! # FINGERPRINT FORMAT — the durable identity of this format (§5.6)
//!
//! SHA-256 (BCrypt, "Microsoft Primitive Provider") over exactly this byte
//! sequence:
//!
//! 1. the primary stream's full content bytes, unadorned;
//! 2. for each named alternate stream, sorted by its UTF-16 name (volumes may
//!    enumerate in their own order; the primary `::$DATA` entry is skipped): the
//!    stream's
//!    reported name (`:name:$DATA`) as UTF-16LE bytes; two 0x00 bytes, the
//!    UTF-16 NUL terminator (a stream name can never contain U+0000, so the
//!    first NUL element ends the name unambiguously); the stream's content
//!    length as 8 little-endian bytes, taken from the stream's `EndOfFile`
//!    and cross-checked against the bytes actually hashed — a mismatch
//!    errors rather than hashing a lying construction; and the stream's
//!    full content bytes.
//!
//! The length in (c) pins where each stream's content ends, so the whole
//! construction parses one way: primary content, then per stream
//! name-terminator-length-content. An empty file with no streams hashes
//! exactly its (empty) bytes; every stream adds name + terminator + length +
//! content, the name hashed BEFORE its content. This format is deliberately
//! NOT the fake's FNV test digest (§5.6 vs test cost); fingerprints are never
//! compared across implementations.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED, ERROR_FILE_NOT_FOUND,
    ERROR_HANDLE_EOF, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES,
    ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, GENERIC_READ, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, NTSTATUS,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
    FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_NAME_OPENED, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_STREAM_INFO,
    FileAttributeTagInfo, FileBasicInfo, FileFullDirectoryInfo, FileIdExtdDirectoryInfo,
    FileIdInfo, FileStandardInfo, FileStreamInfo, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    GetVolumePathNameW, OPEN_EXISTING, ReadFile, VOLUME_NAME_DOS, VOLUME_NAME_GUID,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_REMOTE, DRIVE_REMOVABLE};

use mdfile_core::ops::fs::{
    Attrs, ContentFingerprint, DirEntry, FileIdentity, FileInfo, Reparse, Times, VolumeCaps,
    VolumeId, VolumeInfo,
};

use super::WinFs;

// Capability bits and reparse tags from the Windows SDK, declared here
// because this crate's windows-sys feature set does not expose
// `Win32_System_SystemServices` (its module is feature-gated). The values are
// the SDK's own, byte-identical to windows-sys 0.59's definitions of the same
// constants; reaching them by adding a feature would edit Cargo.toml, which
// is outside this task's file boundary.
const FILE_NAMED_STREAMS: u32 = 0x0004_0000;
const FILE_SUPPORTS_ENCRYPTION: u32 = 0x0002_0000;
const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x0000_0040;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0x0000_F000;

/// A BCrypt handle (algorithm or hash object).
type BcryptHandle = *mut core::ffi::c_void;

// The handful of BCrypt calls the §5.6 fingerprint needs, declared here for
// the same reason as the constants above (`Win32_Security_Cryptography` is
// not in this crate's windows-sys feature set). The signatures mirror
// windows-sys 0.59's declarations of the same stable bcrypt.dll functions.
#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptOpenAlgorithmProvider(
        phalgorithm: *mut BcryptHandle,
        pszalgid: *const u16,
        pszimplementation: *const u16,
        dwflags: u32,
    ) -> NTSTATUS;
    fn BCryptGetProperty(
        hobject: BcryptHandle,
        pszproperty: *const u16,
        pboutput: *mut u8,
        cboutput: u32,
        pcbresult: *mut u32,
        dwflags: u32,
    ) -> NTSTATUS;
    fn BCryptCreateHash(
        halgorithm: BcryptHandle,
        phhash: *mut BcryptHandle,
        pbhashobject: *mut u8,
        cbhashobject: u32,
        pbsecret: *const u8,
        cbsecret: u32,
        dwflags: u32,
    ) -> NTSTATUS;
    fn BCryptHashData(
        hhash: BcryptHandle,
        pbinput: *const u8,
        cbinput: u32,
        dwflags: u32,
    ) -> NTSTATUS;
    fn BCryptFinishHash(
        hhash: BcryptHandle,
        pboutput: *mut u8,
        cboutput: u32,
        dwflags: u32,
    ) -> NTSTATUS;
    fn BCryptDestroyHash(hhash: BcryptHandle) -> NTSTATUS;
    fn BCryptCloseAlgorithmProvider(halgorithm: BcryptHandle, dwflags: u32) -> NTSTATUS;
}

/// A fixed 64 KiB enumeration buffer, 8-byte aligned (u64 array) because the
/// kernel lays the variable-length info entries out at 8-byte offsets. Its
/// size never grows with the number of children or streams.
const ENUM_BUFFER_BYTES: u32 = 64 * 1024;
const ENUM_BUFFER_U64: usize = ENUM_BUFFER_BYTES as usize / 8;

/// A fixed 64 KiB read buffer for fingerprinting; read buffers stay
/// fixed-size, never growing with the file's size.
const READ_BUFFER: usize = 64 * 1024;

// The read surface's bodies. A trait cannot legally be split across several
// `impl Fs for WinFs` blocks (coherence rejects the second), so each module
// owns its calls as inherent `*_impl` methods on `WinFs` — the fake's own
// pattern — and mod.rs hosts the one pure-delegation trait impl.
impl WinFs {
    pub(super) fn stat_impl(&mut self, path: &Path) -> io::Result<FileInfo> {
        // Opened for attribute queries only (never a data read), and with
        // FILE_FLAG_OPEN_REPARSE_POINT: stat of a symlink must stat the LINK
        // itself, and a placeholder must not be opened in a way that could
        // hydrate it (PLAN §5.4).
        let handle = open_query_handle(path)?;
        let _guard = HandleGuard(handle);
        let identity = identity_of_handle(handle);

        let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `standard` is a valid out-buffer of exactly the documented size.
        if unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileStandardInfo,
                std::ptr::addr_of_mut!(standard).cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        } == 0
        {
            return Err(io_error_from_last_error());
        }

        let basic = basic_info(handle)?;
        let tag = reparse_tag(handle, basic.FileAttributes)?;

        let mut attrs = attrs_from_windows(basic.FileAttributes);
        if standard.Directory != 0 {
            // The standard info's directory flag is authoritative; NTFS also
            // carries the attribute bit, FAT-like volumes may not.
            attrs = attrs.union(Attrs::DIRECTORY);
        }

        // A volume that cannot hold streams reports none. One that fails to say
        // reads as "may have some": a move then refuses rather than lose them.
        let (has_alt_streams, alt_stream_bytes) = stream_summary(handle).unwrap_or((true, 0));

        Ok(FileInfo {
            identity,
            size: standard.EndOfFile.max(0) as u64,
            alt_stream_bytes,
            has_alt_streams,
            times: Times {
                created: filetime_to_unix_seconds(basic.CreationTime),
                modified: filetime_to_unix_seconds(basic.LastWriteTime),
            },
            attrs,
            reparse: reparse_from_windows(basic.FileAttributes, tag),
        })
    }

    pub(super) fn read_dir_impl(&mut self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let wide = to_wide(path);
        // Listing handle: directory-list access plus attribute queries, sharing
        // everything so the listing never blocks the directory's other users.
        // A link is opened as itself and refused below, so a folder swapped for a
        // junction since planning looked at it is never walked into.
        // SAFETY: `wide` is NUL-terminated UTF-16; the security-attribute and
        // template arguments are null because none are needed.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io_error_from_last_error());
        }
        let _guard = HandleGuard(handle);
        refuse_link(handle)?;

        // The children's volume serial comes from the SAME handle: one query
        // for the whole listing (review §11 — metadata in the same call as
        // enumeration, no per-child reopen for the common case).
        let volume = identity_of_handle(handle).map(|identity| identity.volume);

        let mut entries = Vec::new();
        let mut buf = [0u64; ENUM_BUFFER_U64];
        let mut with_ids = true;
        loop {
            let class = if with_ids {
                FileIdExtdDirectoryInfo
            } else {
                FileFullDirectoryInfo
            };
            // SAFETY: the buffer is 64 KiB of 8-byte-aligned storage, exactly
            // the size passed; the kernel fills complete entries only.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle,
                    class,
                    buf.as_mut_ptr().cast(),
                    ENUM_BUFFER_BYTES,
                )
            };
            if ok == 0 {
                // SAFETY: GetLastError is meaningful immediately after the
                // failed call above and before any other call.
                match unsafe { GetLastError() } {
                    ERROR_NO_MORE_FILES => break,
                    ERROR_INVALID_PARAMETER
                    | ERROR_INVALID_FUNCTION
                    | ERROR_NOT_SUPPORTED
                    | ERROR_CALL_NOT_IMPLEMENTED
                        if with_ids && entries.is_empty() =>
                    {
                        with_ids = false;
                        continue;
                    }
                    code => return Err(io_error_from_win32(code)),
                }
            }
            let mut offset = 0usize;
            loop {
                // SAFETY: the entry chain lies within the buffer; every offset is
                // 8-byte aligned as the kernel guarantees, and the class asked for
                // says which record is there.
                let entry = unsafe {
                    let record = buf.as_ptr().cast::<u8>().add(offset);
                    if with_ids {
                        ListedEntry::with_id(&*record.cast::<FILE_ID_EXTD_DIR_INFO>())
                    } else {
                        ListedEntry::without_id(&*record.cast::<FILE_FULL_DIR_INFO>())
                    }
                };
                // Both classes list "." and "..", which are no children.
                let dots = [[0x2E].as_slice(), &[0x2E, 0x2E]];
                if !dots.contains(&entry.name) {
                    let (name, name_is_approximate) = match String::from_utf16(entry.name) {
                        Ok(name) => (name, false),
                        Err(_) => (String::from_utf16_lossy(entry.name), true),
                    };
                    let identity = volume
                        .zip(entry.file)
                        .map(|(volume, file)| FileIdentity { volume, file });
                    entries.push(DirEntry {
                        name,
                        name_is_approximate,
                        on_disk: entry.on_disk.max(0) as u64,
                        info: FileInfo {
                            identity,
                            size: entry.size.max(0) as u64,
                            // Honest gap (module doc): enumeration cannot
                            // report alternate streams; `stat` is the
                            // exact source.
                            alt_stream_bytes: 0,
                            has_alt_streams: false,
                            times: Times {
                                created: filetime_to_unix_seconds(entry.created),
                                modified: filetime_to_unix_seconds(entry.modified),
                            },
                            attrs: attrs_from_windows(entry.attributes),
                            reparse: reparse_from_windows(entry.attributes, entry.tag),
                        },
                    });
                }
                if entry.next == 0 {
                    break;
                }
                offset += entry.next as usize;
            }
        }
        Ok(entries)
    }

    pub(super) fn volume_impl(&mut self, path: &Path) -> io::Result<VolumeInfo> {
        // Links are followed: the volume that matters is where a write lands.
        let handle = open_followed_handle(path)?;
        let _guard = HandleGuard(handle);

        let mut serial: u32 = 0;
        let mut flags: u32 = 0;
        let mut fs_name = [0u16; 64];
        // SAFETY: the serial and flags out-pointers are valid u32s and the
        // file system name buffer is passed with its exact length; the unused
        // volume-name and component-length outputs are null, as documented.
        if unsafe {
            GetVolumeInformationByHandleW(
                handle,
                std::ptr::null_mut(),
                0,
                &mut serial,
                std::ptr::null_mut(),
                &mut flags,
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        } == 0
        {
            return Err(io_error_from_last_error());
        }

        // Free space and drive type are asked of the volume's own root, found from
        // where the path really is: a drive letter's root, a folder a volume is
        // mounted in, or a share.
        let root = volume_root(&final_path_of(handle)?)?;
        let wide = to_wide(&root);
        let mut free_bytes: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        // SAFETY: three valid u64 out-parameters; `wide` is NUL-terminated.
        if unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                std::ptr::addr_of_mut!(free_bytes),
                std::ptr::addr_of_mut!(total_bytes),
                std::ptr::addr_of_mut!(total_free),
            )
        } == 0
        {
            return Err(io_error_from_last_error());
        }

        // SAFETY: `wide` is NUL-terminated UTF-16 ending in a separator.
        let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };

        // The VolumeId comes from the SAME FileIdInfo probe that decides
        // identity_comparable — one identity source per volume. Deviation,
        // recorded honestly: the contract's GetVolumeInformationByHandleW
        // serial (u32) disagrees with FILE_ID_INFO.VolumeSerialNumber on this
        // Windows build (10.0.26300; observed 2857517059 vs
        // 1633208402887983107), and the engine's invariant that a stat's
        // identity and its volume's id agree requires the identity's own
        // source to win. Where the probe fails, the u32 serial stands in
        // (identity_comparable is false there, so no identity is ever
        // compared against it).
        let id = match identity_of_handle(handle) {
            Some(identity) => identity.volume,
            None => VolumeId(u64::from(serial)),
        };

        // Capabilities are built from what the volume itself reports in the
        // same call (the FILE_* support flags), never from its file system's
        // name alone. The largest file is the exception: no flag says it.
        let name_length = fs_name.iter().position(|unit| *unit == 0).unwrap_or(0);
        let fat =
            ["FAT", "FAT32"].contains(&String::from_utf16_lossy(&fs_name[..name_length]).as_str());
        let caps = VolumeCaps {
            named_streams: flags & FILE_NAMED_STREAMS != 0,
            sparse: flags & FILE_SUPPORTS_SPARSE_FILES != 0,
            encryption: flags & FILE_SUPPORTS_ENCRYPTION != 0,
            // Honest gap: per-directory WSL sensitivity is a later refinement;
            // until then no volume claims case-sensitive directories.
            case_sensitive_dirs: false,
            // Probed this very call: comparability is claimed only if
            // FileIdInfo answered on a handle under this volume. Where it
            // refuses, the planner refuses destructive steps (PLAN §5.4).
            identity_comparable: identity_of_handle(handle).is_some(),
            removable: drive_type == DRIVE_REMOVABLE,
            network: drive_type == DRIVE_REMOTE || is_unc(&root),
            max_file_bytes: fat.then_some(u64::from(u32::MAX)),
        };

        Ok(VolumeInfo {
            id,
            free_bytes,
            caps,
        })
    }

    pub(super) fn final_path_impl(&mut self, path: &Path) -> io::Result<PathBuf> {
        let guard = HandleGuard(open_followed_handle(path)?);
        final_path_of(guard.0)
    }

    pub(super) fn fingerprint_impl(&mut self, path: &Path) -> io::Result<ContentFingerprint> {
        let wide = to_wide(path);
        let guard = self.open_content(path)?;
        let handle = guard.0;

        let mut hasher = Sha256::new()?;
        // The primary stream is hashed unadorned and first (format spec above).
        hasher.hash_file_to_eof(handle)?;

        // Then every named stream, sorted by name, name before content. The names
        // stay raw UTF-16: a lossy one would open another stream or none.
        for name_u16 in named_stream_names(handle)? {
            hasher.hash_bytes(&utf16_le_bytes(&name_u16))?;
            hasher.hash_bytes(&[0x00, 0x00])?; // the documented NUL terminator
            let stream_wide = wide_with_suffix(&wide, &name_u16);
            let stream_guard = open_to_read(&stream_wide)?;
            let stream_handle = stream_guard.0;
            let expected = stream_size(stream_handle)?;
            hasher.hash_bytes(&expected.to_le_bytes())?;
            let hashed = hasher.hash_file_to_eof(stream_handle)?;
            if hashed != expected {
                // The stream changed while being hashed; the length already in
                // the digest no longer matches the bytes. The engine treats an
                // unprovable file as uncertain — fail, never lie.
                return Err(io::Error::other(
                    "alternate stream changed while being hashed",
                ));
            }
            drop(stream_guard);
        }
        let digest = hasher.finish()?;
        Ok(ContentFingerprint(digest.to_vec()))
    }

    pub(super) fn adds_nothing_impl(&mut self, partial: &Path, source: &Path) -> io::Result<bool> {
        let part = self.open_content(partial)?;
        let whole = self.open_content(source)?;
        if !is_part_of(part.0, whole.0)? {
            return Ok(false);
        }
        let known = named_stream_names(whole.0)?;
        for stream in named_stream_names(part.0)? {
            if !known.contains(&stream) {
                return Ok(false);
            }
            let part = open_to_read(&wide_with_suffix(&to_wide(partial), &stream))?;
            let whole = open_to_read(&wide_with_suffix(&to_wide(source), &stream))?;
            if !is_part_of(part.0, whole.0)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Open a file's own content to read. Sharing everything, so that a verification
    /// never blocks the file's other users. A link is refused.
    fn open_content(&mut self, path: &Path) -> io::Result<HandleGuard> {
        // Refuse placeholders before any open: reading one would trigger a
        // download (PLAN §5.4). Hydrated cloud files (a Placeholder reparse
        // without the recall bits) read locally by design.
        let info = self.stat_impl(path)?;
        if info.attrs.contains(Attrs::PLACEHOLDER) {
            return Err(io::Error::other(
                "refusing to read a cloud placeholder; it would trigger a download",
            ));
        }
        if info.is_dir() {
            return Err(io::Error::other("is a directory"));
        }
        let guard = open_to_read(&to_wide(path))?;
        refuse_followed_link(path, guard.0)?;
        Ok(guard)
    }
}

/// One listed child, from either record Windows lists them in.
struct ListedEntry<'a> {
    name: &'a [u16],
    file: Option<u128>,
    size: i64,
    on_disk: i64,
    created: i64,
    modified: i64,
    attributes: u32,
    tag: u32,
    next: u32,
}

impl<'a> ListedEntry<'a> {
    /// # Safety
    /// `entry` is a record the kernel wrote, with its name stored behind it.
    unsafe fn with_id(entry: &'a FILE_ID_EXTD_DIR_INFO) -> Self {
        ListedEntry {
            // SAFETY: the name is FileNameLength bytes of UTF-16 at `FileName`.
            name: unsafe {
                std::slice::from_raw_parts(
                    std::ptr::addr_of!(entry.FileName).cast::<u16>(),
                    entry.FileNameLength as usize / 2,
                )
            },
            file: Some(u128::from_le_bytes(entry.FileId.Identifier)),
            size: entry.EndOfFile,
            on_disk: entry.AllocationSize,
            created: entry.CreationTime,
            modified: entry.LastWriteTime,
            attributes: entry.FileAttributes,
            tag: entry.ReparsePointTag,
            next: entry.NextEntryOffset,
        }
    }

    /// # Safety
    /// As [`Self::with_id`].
    unsafe fn without_id(entry: &'a FILE_FULL_DIR_INFO) -> Self {
        ListedEntry {
            // SAFETY: the name is FileNameLength bytes of UTF-16 at `FileName`.
            name: unsafe {
                std::slice::from_raw_parts(
                    std::ptr::addr_of!(entry.FileName).cast::<u16>(),
                    entry.FileNameLength as usize / 2,
                )
            },
            file: None,
            size: entry.EndOfFile,
            on_disk: entry.AllocationSize,
            created: entry.CreationTime,
            modified: entry.LastWriteTime,
            attributes: entry.FileAttributes,
            // For a reparse point this field carries its tag.
            tag: entry.EaSize,
            next: entry.NextEntryOffset,
        }
    }
}

/// Fill `buf` from `handle` as far as the file goes, and say how far that was.
fn read_full(handle: HANDLE, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let rest = &mut buf[filled..];
        let mut read: u32 = 0;
        // SAFETY: the buffer is passed with its own length; a synchronous
        // (non-overlapped) handle takes a null OVERLAPPED.
        if unsafe {
            ReadFile(
                handle,
                rest.as_mut_ptr(),
                rest.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io_error_from_last_error());
        }
        if read == 0 {
            break;
        }
        filled += read as usize;
    }
    Ok(filled)
}

/// Whether every block of the open stream `part` is the same block of `whole`, or
/// zeros: what a write that never finished, or never reached the disk, leaves.
fn is_part_of(part: HANDLE, whole: HANDLE) -> io::Result<bool> {
    const BLOCK: usize = 4096;
    let mut part_buf = vec![0u8; READ_BUFFER];
    let mut whole_buf = vec![0u8; READ_BUFFER];
    loop {
        let part_len = read_full(part, &mut part_buf)?;
        let whole_len = read_full(whole, &mut whole_buf)?;
        if part_len > whole_len {
            return Ok(false);
        }
        let same = part_buf[..part_len]
            .chunks(BLOCK)
            .zip(whole_buf[..whole_len].chunks(BLOCK))
            .all(|(part, whole)| {
                *part == whole[..part.len()] || part.iter().all(|byte| *byte == 0)
            });
        if !same {
            return Ok(false);
        }
        if part_len < READ_BUFFER {
            return Ok(true);
        }
    }
}

/// Open a file or stream to read, sharing everything.
fn open_to_read(name: &[u16]) -> io::Result<HandleGuard> {
    // SAFETY: `name` is NUL-terminated UTF-16; the other arguments are plain values
    // and nulls that need nothing.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io_error_from_last_error());
    }
    Ok(HandleGuard(handle))
}

// ---- helpers shared with the write surface and the journal (pub(super)) ----

/// Open `path` with attribute-query access only (never for a data read),
/// sharing read/write/delete so a planning stat never blocks anyone.
/// `FILE_FLAG_BACKUP_SEMANTICS` lets directories open;
/// `FILE_FLAG_OPEN_REPARSE_POINT` keeps reparse points unopened so the caller
/// sees the link itself, never the target, and a placeholder is not hydrated.
pub(crate) fn open_query_handle(path: &Path) -> io::Result<HANDLE> {
    let wide = to_wide(path);
    // SAFETY: `wide` is NUL-terminated UTF-16; the security descriptor and
    // template arguments are null because none are needed.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io_error_from_last_error())
    } else {
        Ok(handle)
    }
}

/// Open where `path` leads, links followed, for attribute queries only.
pub(super) fn open_followed_handle(path: &Path) -> io::Result<HANDLE> {
    let wide = to_wide(path);
    // SAFETY: `wide` is NUL-terminated UTF-16; the security descriptor and
    // template arguments are null because none are needed.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io_error_from_last_error())
    } else {
        Ok(handle)
    }
}

/// An open handle's times and attributes, which every volume can tell.
pub(super) fn basic_info(handle: HANDLE) -> io::Result<FILE_BASIC_INFO> {
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `basic` is a valid out-buffer of exactly the documented size.
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            std::ptr::addr_of_mut!(basic).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io_error_from_last_error());
    }
    Ok(basic)
}

/// What kind of reparse point an open handle with these `attributes` is; 0 for none. FAT
/// has no such thing and answers the question with an error, so only a reparse point is
/// asked.
fn reparse_tag(handle: HANDLE, attributes: u32) -> io::Result<u32> {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(0);
    }
    let mut tag: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `tag` is a valid out-buffer of exactly the documented size.
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileAttributeTagInfo,
            std::ptr::addr_of_mut!(tag).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    } == 0
    {
        return Err(io_error_from_last_error());
    }
    Ok(tag.ReparseTag)
}

/// Refuse an open handle that is a link's own.
pub(super) fn refuse_link(handle: HANDLE) -> io::Result<()> {
    if basic_info(handle)?.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(link_refused());
    }
    Ok(())
}

/// What every call that must not act through a link answers for one.
pub(super) fn link_refused() -> io::Error {
    io::Error::other("this name is a link, which is never followed here")
}

/// Refuse `handle` when opening `path` went through a link in its last component:
/// the name must be a plain entry, and the very one the handle holds. Planning has
/// already refused links; this catches one that took the name since.
pub(super) fn refuse_followed_link(path: &Path, handle: HANDLE) -> io::Result<()> {
    let named = HandleGuard(open_query_handle(path)?);
    refuse_link(named.0)?;
    match (identity_of_handle(named.0), identity_of_handle(handle)) {
        (Some(named), Some(opened)) if named != opened => Err(io::Error::other(
            "another file took the name while it was being opened",
        )),
        _ => Ok(()),
    }
}

/// UTF-16 with a NUL terminator, the shape every `*W` path argument takes. An
/// absolute path takes its verbatim form (`\\?\`), which Windows neither cuts at 260
/// characters nor "corrects": `report.` stays `report.` and is not `report`.
pub(super) fn to_wide(path: &Path) -> Vec<u16> {
    let mut wide = verbatim(path).unwrap_or_else(|| path.as_os_str().encode_wide().collect());
    wide.push(0);
    wide
}

/// The verbatim form of an absolute drive or share path; `None` for every other
/// kind, and for a path with `..` in it, which only the normal form resolves.
fn verbatim(path: &Path) -> Option<Vec<u16>> {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return None;
    };
    let mut wide: Vec<u16> = Vec::new();
    match prefix.kind() {
        Prefix::Disk(letter) => {
            wide.extend(format!(r"\\?\{}:", letter as char).encode_utf16());
        }
        Prefix::UNC(server, share) => {
            wide.extend(r"\\?\UNC\".encode_utf16());
            wide.extend(server.encode_wide());
            wide.push(u16::from(b'\\'));
            wide.extend(share.encode_wide());
        }
        _ => return None,
    }
    if components.next() != Some(Component::RootDir) {
        return None; // `C:name` is relative to the drive's current folder
    }
    let root_length = wide.len();
    for component in components {
        let Component::Normal(name) = component else {
            return None;
        };
        wide.push(u16::from(b'\\'));
        wide.extend(name.encode_wide());
    }
    if wide.len() == root_length {
        wide.push(u16::from(b'\\'));
    }
    Some(wide)
}

/// A path as people write it, from the verbatim form Windows hands back.
fn without_verbatim_prefix(wide: &[u16]) -> PathBuf {
    let path = PathBuf::from(OsString::from_wide(wide));
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path;
    };
    let mut plain = match prefix.kind() {
        Prefix::VerbatimDisk(letter) => OsString::from(format!("{}:\\", letter as char)),
        Prefix::VerbatimUNC(server, share) => {
            let mut root = OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            root.push(r"\");
            root
        }
        _ => return path, // a volume without a letter keeps its GUID form
    };
    let rest = components.as_path();
    plain.push(rest.strip_prefix(r"\").unwrap_or(rest));
    PathBuf::from(plain)
}

/// Where an open handle really is, links, `subst` and mapped drives resolved.
pub(crate) fn final_path_of(handle: HANDLE) -> io::Result<PathBuf> {
    let mut error = None;
    // A normalized name needs rights on every parent; the opened name does not. A
    // volume mounted nowhere has no DOS name at all.
    for flags in [
        FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        FILE_NAME_OPENED | VOLUME_NAME_DOS,
        FILE_NAME_NORMALIZED | VOLUME_NAME_GUID,
    ] {
        let mut buffer = vec![0u16; 512];
        loop {
            // SAFETY: the buffer is passed with its own length.
            let length = unsafe {
                GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, flags)
            } as usize;
            if length == 0 {
                error.get_or_insert_with(io_error_from_last_error);
                break;
            }
            if length < buffer.len() {
                return Ok(without_verbatim_prefix(&buffer[..length]));
            }
            // Too small: the answer was the size it needs, terminator included.
            buffer.resize(length + 1, 0);
        }
    }
    Err(error.unwrap_or_else(|| io::Error::other("this volume cannot name the path")))
}

/// The root of the volume a real path is on, ending in a separator.
pub(super) fn volume_root(path: &Path) -> io::Result<PathBuf> {
    let wide = to_wide(path);
    // The root is a prefix of the path, plus a separator and the terminator.
    let mut buffer = vec![0u16; wide.len() + 2];
    // SAFETY: `wide` is NUL-terminated and the buffer is passed with its length.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) } == 0 {
        return Err(io_error_from_last_error());
    }
    let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
    Ok(without_verbatim_prefix(&buffer[..length]))
}

/// Close an open handle exactly once, on every path including errors.
pub(crate) struct HandleGuard(pub HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW in this module and is
        // closed here once, on every path.
        unsafe { CloseHandle(self.0) };
    }
}

/// The last Win32 error as the `Fs` surface's io error: `NotFound` for
/// missing paths, `PermissionDenied` for access denied, everything else the
/// raw os error (which also carries its own kind mapping).
pub(super) fn io_error_from_last_error() -> io::Error {
    // SAFETY: meaningful immediately after a failing Win32 call.
    let code = unsafe { GetLastError() };
    io_error_from_win32(code)
}

pub(super) fn io_error_from_win32(code: u32) -> io::Error {
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => io::Error::new(
            io::ErrorKind::NotFound,
            format!("path not found (os error {code})"),
        ),
        ERROR_ACCESS_DENIED => io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("access denied (os error {code})"),
        ),
        code => io::Error::from_raw_os_error(code as i32),
    }
}

/// The volume serial + 128-bit file id of an open handle, or `None` where the
/// volume refuses the query (some network paths). `stat` reports what it got;
/// `volume()` derives `identity_comparable` from the same probe.
pub(crate) fn identity_of_handle(handle: HANDLE) -> Option<FileIdentity> {
    let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid out-buffer of exactly the documented size and
    // all-zero is a valid bit pattern for its integer/byte fields.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            std::ptr::addr_of_mut!(info).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(FileIdentity {
        volume: VolumeId(info.VolumeSerialNumber),
        file: u128::from_le_bytes(info.FileId.Identifier),
    })
}

/// Windows attribute bits to the engine's `Attrs`, 1:1 for the bits the
/// engine plans against; `PLACEHOLDER` exactly when a recall-on-open/data
/// bit says the content is not local (PLAN §5.4).
pub(super) fn attrs_from_windows(attributes: u32) -> Attrs {
    let mut attrs = Attrs::default();
    let mut set = |when: bool, attr: Attrs| {
        if when {
            attrs = attrs.union(attr);
        }
    };
    set(attributes & FILE_ATTRIBUTE_DIRECTORY != 0, Attrs::DIRECTORY);
    set(attributes & FILE_ATTRIBUTE_READONLY != 0, Attrs::READONLY);
    set(attributes & FILE_ATTRIBUTE_HIDDEN != 0, Attrs::HIDDEN);
    set(attributes & FILE_ATTRIBUTE_SYSTEM != 0, Attrs::SYSTEM);
    set(attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0, Attrs::SPARSE);
    set(attributes & FILE_ATTRIBUTE_ENCRYPTED != 0, Attrs::ENCRYPTED);
    set(
        attributes & FILE_ATTRIBUTE_COMPRESSED != 0,
        Attrs::COMPRESSED,
    );
    set(
        attributes & (FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0,
        Attrs::PLACEHOLDER,
    );
    attrs
}

/// The reparse classification (review §7: classify before deciding how to
/// copy). No reparse attribute means no tag; otherwise Symlink, Junction,
/// cloud-family Placeholder, and everything else Other.
pub(super) fn reparse_from_windows(attributes: u32, tag: u32) -> Option<Reparse> {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return None;
    }
    if tag == IO_REPARSE_TAG_SYMLINK {
        return Some(Reparse::Symlink);
    }
    if tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Some(Reparse::Junction);
    }
    if is_cloud_tag(tag)
        || attributes & (FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
    {
        return Some(Reparse::Placeholder);
    }
    Some(Reparse::Other)
}

/// FILETIME (100 ns ticks since 1601-01-01 UTC) to whole Unix seconds — the
/// fixed epoch chosen here, matching `std::time::SystemTime`'s (and the rest
/// of this crate's) convention; the engine only ever compares times.
/// 11,644,473,600 seconds lie between the 1601 and 1970 epochs. The i128
/// division truncates toward zero (identical to flooring for every FILETIME
/// that can occur), and the result is clamped into i64. (The write surface's
/// inverse lives in writes.rs.)
pub(super) fn filetime_to_unix_seconds(filetime: i64) -> i64 {
    const TICKS_PER_SECOND: i128 = 10_000_000;
    const WINDOWS_TO_UNIX_SECONDS: i128 = 11_644_473_600;
    let ticks = i128::from(filetime);
    let seconds = ticks / TICKS_PER_SECOND - WINDOWS_TO_UNIX_SECONDS;
    seconds.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

// ---- internals ----

/// The cloud reparse family: `IO_REPARSE_TAG_CLOUD_x` is the fixed
/// `IO_REPARSE_TAG_CLOUD` prefix with the provider nibble (isolated by
/// `IO_REPARSE_TAG_CLOUD_MASK`) varying.
fn is_cloud_tag(tag: u32) -> bool {
    tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
}

/// The streams of a FILE handle from ONE `FileStreamInfo` call: a file's
/// stream list arrives whole in a single call and does not paginate, and on
/// this Windows build (10.0.26300) later calls keep returning SUCCESS with no
/// new data — a repeat-until-`ERROR_NO_MORE_FILES` loop spins forever, which
/// the first test run proved the hard way. `ERROR_NO_MORE_FILES` on the first
/// call (stream-less files, directories on some volumes) means an empty
/// list, and so does a volume that has no such call to answer (FAT, exFAT). A
/// stream list that does not fit one 64 KiB call is an error: a fingerprint that
/// silently truncated its stream coverage would lie.
fn stream_entries(handle: HANDLE) -> io::Result<Vec<(Vec<u16>, u64)>> {
    let mut entries = Vec::new();
    let mut buf = [0u64; ENUM_BUFFER_U64];
    // SAFETY: 64 KiB of 8-byte-aligned storage, exactly the size passed.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStreamInfo,
            buf.as_mut_ptr().cast(),
            ENUM_BUFFER_BYTES,
        )
    };
    if ok == 0 {
        // SAFETY: immediately after the failed call above.
        let code = unsafe { GetLastError() };
        return match code {
            ERROR_NO_MORE_FILES
            | ERROR_HANDLE_EOF
            | ERROR_INVALID_PARAMETER
            | ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED
            | ERROR_CALL_NOT_IMPLEMENTED => Ok(entries),
            _ => Err(io_error_from_win32(code)),
        };
    }
    let mut offset = 0usize;
    loop {
        // SAFETY: the entry chain lies within the buffer at 8-byte offsets.
        let entry = unsafe {
            &*buf
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<FILE_STREAM_INFO>()
        };
        let name_chars = entry.StreamNameLength as usize / 2;
        // SAFETY: the name is StreamNameLength bytes of UTF-16 inline at
        // `StreamName`; the record bounds it.
        let name_u16 = unsafe {
            std::slice::from_raw_parts(
                std::ptr::addr_of!(entry.StreamName).cast::<u16>(),
                name_chars,
            )
        };
        let size = entry.StreamSize.max(0) as u64;
        if is_primary_stream(name_u16) {
            entries.push((Vec::new(), size)); // the primary stream, unnamed here
        } else {
            entries.push((name_u16.to_vec(), size));
        }
        if entry.NextEntryOffset == 0 {
            break;
        }
        offset += entry.NextEntryOffset as usize;
    }
    Ok(entries)
}

/// Sum of the named-stream bytes beyond the primary stream, plus whether any
/// exist (one `FileStreamInfo` call; see [`stream_entries`]).
fn stream_summary(handle: HANDLE) -> io::Result<(bool, u64)> {
    let mut any = false;
    let mut bytes = 0u64;
    for (name, size) in stream_entries(handle)? {
        if !name.is_empty() {
            any = true;
            bytes += size;
        }
    }
    Ok((any, bytes))
}

/// A named stream's size as the hash length field, read from the stream's own
/// handle (`EndOfFile`) before the content is hashed.
fn stream_size(handle: HANDLE) -> io::Result<u64> {
    let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: valid out-buffer of exactly the documented size.
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            std::ptr::addr_of_mut!(standard).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(io_error_from_last_error());
    }
    Ok(standard.EndOfFile.max(0) as u64)
}

/// The primary data stream as Windows reports it: `::$DATA`.
fn is_primary_stream(name_u16: &[u16]) -> bool {
    const PRIMARY: [u16; 7] = [0x3A, 0x3A, 0x24, 0x44, 0x41, 0x54, 0x41]; // "::$DATA"
    name_u16 == PRIMARY
}

/// Every named alternate stream's reported name (":name:$DATA"), sorted, without
/// the primary `::$DATA` entry (one `FileStreamInfo` call; see [`stream_entries`]).
pub(super) fn named_stream_names(handle: HANDLE) -> io::Result<Vec<Vec<u16>>> {
    let mut names: Vec<Vec<u16>> = stream_entries(handle)?
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_unstable();
    Ok(names)
}

/// Whether the path itself is a UNC share path (`\\server\share\...`).
fn is_unc(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
        }
        _ => false,
    }
}

/// The UTF-16LE byte encoding of a UTF-16 code-unit slice (stream names are
/// hashed exactly as Windows reported them, before any lossy conversion).
fn utf16_le_bytes(units: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Append a stream name to an already-wide path (`path` + `:name:$DATA`).
pub(super) fn wide_with_suffix(path_wide: &[u16], suffix: &[u16]) -> Vec<u16> {
    let mut wide = path_wide.to_vec();
    wide.pop(); // drop the NUL terminator; the suffix ends with one
    wide.extend_from_slice(suffix);
    wide.push(0);
    wide
}

/// One BCrypt SHA-256 computation. The provider handle and hash object are
/// released by `Drop` on every path, so no error can leak either.
struct Sha256 {
    algorithm: BcryptHandle,
    hash: BcryptHandle,
    /// The hash object's backing memory, kept alive for the handle's lifetime.
    _object: Vec<u8>,
}

impl Sha256 {
    fn new() -> io::Result<Self> {
        let mut algorithm: BcryptHandle = std::ptr::null_mut();
        // SAFETY: valid out-handle pointer; NUL-terminated string constants
        // and a zero flags argument.
        bcrypt_status(
            unsafe {
                BCryptOpenAlgorithmProvider(
                    &mut algorithm,
                    windows_sys::core::w!("SHA256"),
                    windows_sys::core::w!("Microsoft Primitive Provider"),
                    0,
                )
            },
            "BCryptOpenAlgorithmProvider",
        )?;
        // Owned from here on, so a failure below still closes it.
        let mut this = Sha256 {
            algorithm,
            hash: std::ptr::null_mut(),
            _object: Vec::new(),
        };
        let mut object_length: u32 = 0;
        let mut written: u32 = 0;
        // SAFETY: a valid u32 out-buffer of exactly four bytes, as asked.
        bcrypt_status(
            unsafe {
                BCryptGetProperty(
                    algorithm,
                    windows_sys::core::w!("ObjectLength"),
                    std::ptr::addr_of_mut!(object_length).cast(),
                    4,
                    &mut written,
                    0,
                )
            },
            "BCryptGetProperty(BCRYPT_OBJECT_LENGTH)",
        )?;
        this._object = vec![0u8; object_length as usize];
        // SAFETY: valid out-handle pointer; the object buffer is passed with
        // its own length; no secret, no flags.
        bcrypt_status(
            unsafe {
                BCryptCreateHash(
                    algorithm,
                    &mut this.hash,
                    this._object.as_mut_ptr(),
                    object_length,
                    std::ptr::null(),
                    0,
                    0,
                )
            },
            "BCryptCreateHash",
        )?;
        Ok(this)
    }

    /// Absorb arbitrary bytes (stream names, terminators, length fields).
    fn hash_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        // SAFETY: `bytes` is a valid read buffer of its own length.
        let status = unsafe { BCryptHashData(self.hash, bytes.as_ptr(), bytes.len() as u32, 0) };
        bcrypt_status(status, "BCryptHashData")
    }

    /// Read `handle` to EOF in fixed 64 KiB chunks, absorb every byte, and
    /// return the byte count. A read error mid-stream is an io error: the
    /// engine treats an unprovable file as uncertain — the failure is
    /// correct, not a fallback.
    fn hash_file_to_eof(&mut self, handle: HANDLE) -> io::Result<u64> {
        let mut buf = [0u8; READ_BUFFER];
        let mut total = 0u64;
        loop {
            let mut read: u32 = 0;
            // SAFETY: the buffer is passed with its own length; a synchronous
            // (non-overlapped) handle takes a null OVERLAPPED.
            if unsafe {
                ReadFile(
                    handle,
                    buf.as_mut_ptr(),
                    READ_BUFFER as u32,
                    &mut read,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io_error_from_last_error());
            }
            if read == 0 {
                break; // EOF
            }
            // SAFETY: `buf[..read]` holds the bytes just read.
            let status = unsafe { BCryptHashData(self.hash, buf.as_ptr(), read, 0) };
            bcrypt_status(status, "BCryptHashData")?;
            total += u64::from(read);
        }
        Ok(total)
    }

    /// The 32 SHA-256 bytes.
    fn finish(&mut self) -> io::Result<[u8; 32]> {
        let mut digest = [0u8; 32];
        // SAFETY: a valid 32-byte out-buffer for SHA-256's digest length.
        bcrypt_status(
            unsafe { BCryptFinishHash(self.hash, digest.as_mut_ptr(), 32, 0) },
            "BCryptFinishHash",
        )?;
        Ok(digest)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        // SAFETY: the hash handle came from BCryptCreateHash and is destroyed
        // exactly once here, on every path.
        if !self.hash.is_null() {
            unsafe { BCryptDestroyHash(self.hash) };
        }
        // SAFETY: the algorithm handle came from BCryptOpenAlgorithmProvider
        // and is closed exactly once here, on every path.
        unsafe { BCryptCloseAlgorithmProvider(self.algorithm, 0) };
    }
}

/// An NTSTATUS below zero is a failure.
fn bcrypt_status(status: i32, what: &'static str) -> io::Result<()> {
    if status >= 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{what} failed with NTSTATUS 0x{:08X}",
            status as u32
        )))
    }
}

// ---- tests ----

// These tests run on the local machine's temp NTFS volume only. Every fixture
// is a fresh `std::env::temp_dir()` directory with the pid and test name in
// it, created here and removed at the end (cleanup failures tolerated).
// Nothing outside the fixture is ever asserted on, written to or deleted; no
// network drives, no removable media, no other volumes.

#[cfg(test)]
mod tests {
    use super::*;
    use mdfile_core::ops::Fs; // the tests drive WinFs through the trait surface
    use std::path::PathBuf;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, SetFileAttributesW,
    };

    /// A fresh fixture directory, cleared of any previous run's leftovers.
    fn fixture(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mdfile_win_t3_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test fixture dir");
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated UTF-16; a plain attribute mask.
        let ok = unsafe { SetFileAttributesW(wide.as_ptr(), attributes) };
        if ok == 0 {
            Err(io_error_from_last_error())
        } else {
            Ok(())
        }
    }

    #[test]
    fn stat_round_trips_size_times_and_identity() {
        let dir = fixture("stat_plain");
        let file = dir.join("plain.txt");
        std::fs::write(&file, b"hello mdfile").expect("fixture write");
        let mut fs = WinFs::new();

        let first = fs.stat(&file).expect("stat of a plain file");
        assert_eq!(first.size, 12);
        assert!(!first.is_dir());
        assert!(first.reparse.is_none());
        let identity = first.identity.expect("NTFS answers FileIdInfo");
        assert_ne!(
            identity.file, 0,
            "the 128-bit file id parses and is nonzero"
        );

        // A second stat sees the same times and the same identity.
        let second = fs.stat(&file).expect("second stat");
        assert_eq!(first.times, second.times);
        assert_eq!(identity, second.identity.expect("identity again"));

        // Sensible whole-second times (past 2020) — the epoch conversion ran.
        assert!(first.times.modified > 1_577_800_000);
        assert!(first.times.created > 1_577_800_000);

        // The identity's volume half is the one `volume` reports.
        let volume = fs.volume(&dir).expect("volume of the fixture");
        assert_eq!(identity.volume, volume.id);

        cleanup(&dir);
    }

    #[test]
    fn stat_directory_has_directory_bit_and_no_size_claim() {
        let dir = fixture("stat_dir");
        let mut fs = WinFs::new();
        let info = fs.stat(&dir).expect("stat of a directory");
        assert!(info.is_dir());
        assert_eq!(info.size, 0, "a directory makes no size claim");
        assert_ne!(
            info.identity.expect("directory identity").file,
            0,
            "directories have ids too"
        );
        assert!(info.reparse.is_none());
        cleanup(&dir);
    }

    #[test]
    fn stat_missing_path_is_not_found() {
        let dir = fixture("stat_missing");
        let mut fs = WinFs::new();
        let err = fs.stat(&dir.join("absent.txt")).expect_err("missing file");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let err = fs
            .stat(&dir.join("absent-dir"))
            .expect_err("missing directory");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        cleanup(&dir);
    }

    #[test]
    fn stat_maps_readonly_and_hidden_attributes() {
        let dir = fixture("stat_attrs");
        let file = dir.join("locked.txt");
        std::fs::write(&file, b"x").expect("fixture write");
        set_attributes(&file, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN)
            .expect("SetFileAttributesW");
        let mut fs = WinFs::new();
        let info = fs.stat(&file).expect("stat of a readonly hidden file");
        assert!(info.attrs.contains(Attrs::READONLY));
        assert!(info.attrs.contains(Attrs::HIDDEN));
        assert!(!info.attrs.contains(Attrs::SYSTEM));
        // Restore so the fixture can still be deleted.
        set_attributes(&file, FILE_ATTRIBUTE_NORMAL).ok();
        cleanup(&dir);
    }

    #[test]
    fn stat_identity_is_stable_across_two_stats_of_the_same_file() {
        let dir = fixture("stat_identity");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"a").expect("fixture write");
        std::fs::write(&b, b"b").expect("fixture write");
        let mut fs = WinFs::new();
        let first = fs.stat(&a).expect("stat a").identity.expect("identity a");
        let again = fs
            .stat(&a)
            .expect("stat a again")
            .identity
            .expect("identity a");
        let other = fs.stat(&b).expect("stat b").identity.expect("identity b");
        assert_eq!(first, again, "the same file, same identity");
        assert_ne!(first, other, "different files, different ids");
        cleanup(&dir);
    }

    #[test]
    fn read_dir_reports_children_matching_stat_without_dot_entries() {
        let dir = fixture("read_dir");
        std::fs::write(dir.join("one.txt"), b"11111").expect("fixture write");
        std::fs::write(dir.join("two.txt"), b"2222222222").expect("fixture write");
        std::fs::write(dir.join("three.txt"), b"3").expect("fixture write");
        std::fs::create_dir(dir.join("subdir")).expect("fixture subdir");
        let empty = dir.join("empty");
        std::fs::create_dir(&empty).expect("fixture empty dir");
        let mut fs = WinFs::new();

        let entries = fs.read_dir(&dir).expect("read_dir");
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["empty", "one.txt", "subdir", "three.txt", "two.txt"],
            "sorted by the volume, no . or .."
        );

        // Every child's metadata equals what stat reports for it (identity,
        // size, attributes, times, reparse) — enumeration carries it all.
        for entry in &entries {
            let child = dir.join(&entry.name);
            assert_eq!(entry.info, fs.stat(&child).expect("stat child"));
        }
        assert!(
            entries.iter().any(|e| e.info.is_dir()),
            "subdir is a directory"
        );

        let empty_entries = fs.read_dir(&empty).expect("read_dir of empty dir");
        assert!(empty_entries.is_empty());

        cleanup(&dir);
    }

    #[test]
    fn volume_reports_the_local_ntfs_temp_volume() {
        let dir = fixture("volume");
        let mut fs = WinFs::new();
        let volume = fs.volume(&dir).expect("volume of the fixture");
        assert!(volume.free_bytes > 0);
        assert!(!volume.caps.network, "local temp, not a share");
        assert!(!volume.caps.removable, "local temp, not removable");
        assert!(
            volume.caps.identity_comparable,
            "NTFS answers FileIdInfo on this machine"
        );
        assert!(!volume.caps.case_sensitive_dirs);
        // The machine's temp volume is NTFS: the caps match the fake's NTFS model.
        assert_eq!(volume.caps, mdfile_core::ops::fs::NTFS);
        cleanup(&dir);
    }

    #[test]
    fn fingerprint_same_content_equal_other_content_different() {
        let dir = fixture("fingerprint_basic");
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, vec![0u8; 1000]).expect("fixture write");
        std::fs::write(&b, vec![7u8; 1000]).expect("fixture write");
        let mut fs = WinFs::new();
        let ha = fs.fingerprint(&a).expect("fingerprint a");
        assert_eq!(ha.0.len(), 32, "SHA-256 digest");
        let ha_again = fs.fingerprint(&a).expect("fingerprint a again");
        assert_eq!(ha, ha_again);
        let hb = fs.fingerprint(&b).expect("fingerprint b");
        assert_ne!(ha, hb);
        cleanup(&dir);
    }

    #[test]
    fn fingerprint_of_a_one_mib_file_is_stable_and_size_matches() {
        let dir = fixture("fingerprint_big");
        let file = dir.join("big.bin");
        let mut out = std::fs::File::create(&file).expect("fixture create");
        // 1 MiB in 4 KiB chunks, each chunk's bytes derived from its index.
        for i in 0..256u32 {
            let mut chunk = [0u8; 4096];
            for (j, byte) in chunk.iter_mut().enumerate() {
                *byte = (i as u8) ^ (j as u8);
            }
            use std::io::Write;
            out.write_all(&chunk).expect("fixture write");
        }
        drop(out);
        let mut fs = WinFs::new();
        let first = fs.fingerprint(&file).expect("fingerprint 1 MiB");
        let second = fs.fingerprint(&file).expect("re-fingerprint 1 MiB");
        assert_eq!(first, second);
        assert_eq!(fs.stat(&file).expect("stat").size, 1024 * 1024);
        cleanup(&dir);
    }

    #[test]
    fn fingerprint_of_a_directory_errors_is_a_directory() {
        let dir = fixture("fingerprint_dir");
        let mut fs = WinFs::new();
        let err = fs
            .fingerprint(&dir)
            .expect_err("fingerprint of a directory");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(err.to_string().contains("is a directory"));
        cleanup(&dir);
    }

    #[test]
    fn fingerprint_and_stat_see_a_named_alternate_stream() {
        let dir = fixture("fingerprint_stream");
        let streamed = dir.join("streamed.txt");
        std::fs::write(&streamed, b"primary content").expect("fixture write");
        // std::fs accepts NTFS "path:stream" syntax on a local NTFS volume.
        let stream_path = dir.join("streamed.txt:note");
        std::fs::write(&stream_path, b"alternate bytes").expect("fixture stream write");
        let plain = dir.join("plain.txt");
        std::fs::write(&plain, b"primary content").expect("fixture write");
        let mut fs = WinFs::new();

        let info = fs.stat(&streamed).expect("stat of streamed file");
        assert!(info.has_alt_streams, "the alternate stream is reported");
        assert_eq!(info.alt_stream_bytes, "alternate bytes".len() as u64);
        let plain_info = fs.stat(&plain).expect("stat of plain file");
        assert!(!plain_info.has_alt_streams);
        assert_eq!(plain_info.alt_stream_bytes, 0);

        let with_stream = fs.fingerprint(&streamed).expect("fingerprint with stream");
        let without_stream = fs.fingerprint(&plain).expect("fingerprint without stream");
        assert_ne!(
            with_stream, without_stream,
            "the stream changes the fingerprint"
        );
        cleanup(&dir);
    }

    #[test]
    fn filetime_seconds_convert_from_whole_unix_seconds() {
        // 2024-01-01T00:00:00Z is 1704067200 Unix seconds, i.e. the FILETIME
        // 133_485_408_000_000_000 (100 ns ticks since 1601-01-01: 1704067200
        // plus 11644473600, times ten million) — the epoch convention pinned
        // here against a literal in both directions.
        const JAN_2024_FILETIME: i64 = 133_485_408_000_000_000;
        assert_eq!(filetime_to_unix_seconds(JAN_2024_FILETIME), 1_704_067_200);
        // Sub-second ticks truncate to whole seconds.
        let with_ticks = JAN_2024_FILETIME + 9_999_999; // just under one second
        assert_eq!(filetime_to_unix_seconds(with_ticks), 1_704_067_200);
        // The epoch itself: FILETIME 0 is 1601-01-01.
        assert_eq!(filetime_to_unix_seconds(0), -11_644_473_600);
    }
}
