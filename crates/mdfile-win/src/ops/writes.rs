//! The write surface of the real Windows adapter (M3 task 3, PLAN §9 task 3):
//! `create_dir`, `copy_file` (`CopyFile2` with its callback), `rename_noreplace`,
//! `flush` (checked `FlushFileBuffers`), `hold`/`remove_via`/`release_hold`
//! (`CreateFileW` handles sharing read only, deletion by identity),
//! `remove_dir_if_empty` and `set_dir_info` — one `impl Fs for WinFs` block,
//! the partition being ops/mod.rs's module list.
//!
//! # The `CopyFile2` contract as implemented
//!
//! - `CopyFile2` with `COPY_FILE_FAIL_IF_EXISTS`, straight to the real
//!   destination name (owner decision 2026-12-20): an occupied destination
//!   fails the call with `ERROR_ALREADY_EXISTS`/`ERROR_FILE_EXISTS` and never
//!   replaces anything.
//! - windows-sys 0.59's Windows SDK header has no
//!   `COPYFILE2_CALLBACK_STREAM_PROGRESS` message; the copied/total figures
//!   ride the `COPYFILE2_CALLBACK_CHUNK_FINISHED` and
//!   `COPYFILE2_CALLBACK_STREAM_FINISHED` messages. Both are forwarded to
//!   [`CopyProgress::progress`](mdfile_core::ops::CopyProgress::progress), counted
//!   across all streams — the callback does no allocation, no formatting, no journal
//!   write, no UI message (the §5.4 house pin).
//! - The destination's identity is reported BEFORE any progress report (the
//!   §5.4 pin): the `COPYFILE2_CALLBACK_STREAM_STARTED` message carries the
//!   destination handle `CopyFile2` opened, and its `FileIdInfo` answer goes
//!   to `destination_identity` first, and the journal line about it is written in that
//!   same callback. If that query fails, nothing is
//!   reported: the engine journals no `DestIdentity` and recovery treats the
//!   copy as unestablishable — honest.
//! - [`Flow::Cancel`](mdfile_core::ops::Flow::Cancel) returns
//!   `COPYFILE2_PROGRESS_CANCEL`; `CopyFile2` then deletes the partial
//!   destination itself and the call's resulting error is mapped to
//!   `Interrupted` so the engine's cancelled path recognises it.
//! - The callback cannot unwind across FFI: a panicking progress sink (only
//!   possible in tests — the engine's sinks cannot panic) is caught and turned
//!   into a cancel request.
//!
//! # Identity convention (whole crate, must match reads.rs)
//!
//! `FileIdentity { volume: VolumeId(FILE_ID_INFO.VolumeSerialNumber), file:
//! u128::from_le_bytes(FileId.Identifier) }` — the 128-bit NTFS file id read
//! little-endian, the volume serial number as the volume id.
//!
//! # Renames and the device
//!
//! `rename_durably` renames through a handle opened with `FILE_FLAG_WRITE_THROUGH` and
//! `FILE_FLAG_NO_BUFFERING`. The first "also causes NTFS to flush any metadata changes, such
//! as a time stamp update or a rename operation, that result from processing the request",
//! and both together also ask the disk to write its own cache through (`CreateFileW`, "Caching
//! Behavior"). A flush after the rename would need write access, which a read-only file, a
//! folder or a file that a scanner reads does not give. What is not shown: nobody has cut the
//! power to try it, not every disk heeds the request, and for FAT, exFAT and servers nothing
//! is documented. The engine therefore looks at the disk again after a cut.
//!
//! # Honest gaps
//!
//! - Security descriptors are not copied: `CopyFile2` does not carry them and
//!   the `Fs` contract says so.
//! - POSIX-semantics deletion (`FILE_DISPOSITION_INFO_EX`) is an NTFS feature; FAT,
//!   exFAT and some servers refuse the class. The fallback is plain delete-on-close,
//!   whose delete lands at the close performed immediately after — the name is gone
//!   when the call returns, the same visible contract. The fallback path is kept
//!   explicit, never hidden.
//! - Creation time is copied after `CopyFile2`, through a handle of its own. A failure
//!   is reported as a loss ([`CopyProgress::lost`](mdfile_core::ops::CopyProgress::lost))
//!   and does not hold a move back: some volumes store no such date. The engine reads the
//!   date back as well, for a server that ignores it and says nothing.
//! - A sparse or compressed file arrives at its full size, and an EFS file is refused
//!   where the destination cannot encrypt; neither expansion is reported.
//! - A cross-volume rename is refused with a plain error (`io::Error::other`);
//!   the engine never plans one, and Windows' `ERROR_NOT_SAME_DEVICE` would
//!   carry no engine-meaningful kind.
//! - `FlushFileBuffers` needs write access, which Windows refuses on a read-only
//!   file. `flush` takes the attribute off for as long as the opens take, puts it
//!   back and then flushes. Each named stream has its own cached data, so each is
//!   flushed through its own handle. A power cut inside that instant leaves the copy without
//!   it, and the engine's attribute check then keeps the source.
//! - A second hold of a held file fails: neither handle shares deletion.
//! - Times are applied with whole-second precision and the Windows-epoch
//!   convention of lib.rs's `local_time`; anything before the Windows epoch
//!   clamps to zero because `FILETIME` cannot represent it.

use std::ffi::c_void;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Duration;

use super::WinFs;
use super::journal::write_from_copy;
use super::reads::{
    HandleGuard, basic_info, identity_of_handle, io_error_from_win32, link_refused,
    named_stream_names, open_query_handle, refuse_followed_link, refuse_link, to_wide,
    wide_with_suffix,
};
use mdfile_core::ops::{Attrs, CopyProgress, FileIdentity, Flow, Hold, Patience, Times};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CALL_NOT_IMPLEMENTED, ERROR_DIR_NOT_EMPTY,
    ERROR_FILE_EXISTS, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SAME_DEVICE,
    ERROR_NOT_SUPPORTED, ERROR_REQUEST_ABORTED, ERROR_SHARING_VIOLATION, FILETIME, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_CALLBACK_STREAM_FINISHED,
    COPYFILE2_CALLBACK_STREAM_STARTED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2,
    CreateDirectoryW, CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SYSTEM, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx,
    FileRenameInfo, FlushFileBuffers, OPEN_EXISTING, ReOpenFile, SetFileInformationByHandle,
    SetFileTime,
};
use windows_sys::Win32::System::WindowsProgramming::COPY_FILE_FAIL_IF_EXISTS;

/// Seconds between the Windows epoch (1601) and the Unix epoch (1970): every
/// Unix-second time converts through this, and `reads.rs`'s
/// `filetime_to_unix_seconds` divides it back out — the two are visibly
/// inverse (that split is the one reads.rs documents).
const UNIX_EPOCH_PRECEDES_WINDOWS_EPOCH_SECS: i128 = 11_644_473_600;
/// `FILETIME` counts 100 ns ticks.
const TICKS_PER_SECOND: i128 = 10_000_000;

/// Map one raw Win32 error code to the error kinds the WRITE surface's `Fs`
/// contract names — `AlreadyExists` for an occupied target,
/// `DirectoryNotEmpty` for a child that appeared, an interruption for an
/// aborted copy — then fall back to reads.rs's shared mapping for the kinds
/// both surfaces name. The OS message rides along in every case.
pub(super) fn io_error_from_win32_write(code: u32) -> io::Error {
    match code {
        ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS => io::Error::new(
            io::ErrorKind::AlreadyExists,
            io::Error::from_raw_os_error(code as i32),
        ),
        ERROR_DIR_NOT_EMPTY => io::Error::new(
            io::ErrorKind::DirectoryNotEmpty,
            io::Error::from_raw_os_error(code as i32),
        ),
        // The engine never plans a cross-volume rename (identity resolution
        // refuses it in planning), so this can only surface as a bug upstream;
        // a plain explicit error beats a kind whose meaning would be lost.
        ERROR_NOT_SAME_DEVICE => io::Error::other("rename across volumes"),
        // A copy aborted mid-flight (externally or by our own cancel request)
        // is an interruption, not an ordinary failure.
        ERROR_REQUEST_ABORTED => io::Error::new(
            io::ErrorKind::Interrupted,
            io::Error::from_raw_os_error(code as i32),
        ),
        code => io_error_from_win32(code),
    }
}

/// How long a file that has just been written may be kept from being renamed: a virus scanner
/// opens it as soon as it is closed, and is done in a moment (the review's gate 34).
const SCANNED: [Duration; 3] = [
    Duration::from_millis(10),
    Duration::from_millis(40),
    Duration::from_millis(100),
];

/// Try again while another program has the file open, [`SCANNED`] long. It is never forced:
/// what is still open then stays where it is.
fn patiently<T>(
    mut wait: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Result<T, u32>,
) -> Result<T, u32> {
    for pause in SCANNED {
        match attempt() {
            Err(ERROR_SHARING_VIOLATION) => wait(pause),
            done => return done,
        }
    }
    attempt()
}

/// Read the thread's last-error slot set by the immediately preceding failing
/// Win32 call and map it through [`io_error_from_win32_write`]. Must be
/// called before any other Win32 call.
fn io_error_from_last_error_write() -> io::Error {
    // SAFETY: GetLastError reads the per-thread error slot the failing call
    // just set; no other Win32 call happens in between.
    io_error_from_win32_write(unsafe { GetLastError() })
}

/// Map a `CopyFile2` `HRESULT`. `HRESULT_FROM_WIN32` failures carry the
/// facility `FACILITY_WIN32` (7) and the raw Win32 code in the low word;
/// anything else is reported verbatim.
fn io_error_from_hresult(hr: i32) -> io::Error {
    let bits = hr as u32;
    if bits & 0xFFFF_0000 == 0x8007_0000 {
        io_error_from_win32_write(bits & 0xFFFF)
    } else {
        io::Error::other(format!("CopyFile2 failed with HRESULT 0x{bits:08X}"))
    }
}

/// One Unix whole second as `FILETIME` ticks: `(unix + epoch gap) * 10^7` ticks,
/// i128 math, clamped into the range a file keeps (a time before the
/// Windows epoch is not representable and clamps to zero). The documented
/// inverse of `reads.rs`'s `filetime_to_unix_seconds`.
fn unix_seconds_to_filetime_ticks(secs: i64) -> i64 {
    let ticks = (i128::from(secs) + UNIX_EPOCH_PRECEDES_WINDOWS_EPOCH_SECS) * TICKS_PER_SECOND;
    ticks.clamp(0, i128::from(i64::MAX)) as i64
}

/// Set times and attributes; a zero field stays as it is.
fn set_basic_info(handle: HANDLE, basic: &FILE_BASIC_INFO) -> io::Result<()> {
    // SAFETY: a handle with FILE_WRITE_ATTRIBUTES and a struct of the exact size.
    if unsafe {
        SetFileInformationByHandle(
            handle,
            FileBasicInfo,
            core::ptr::from_ref(basic).cast::<c_void>(),
            core::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io_error_from_last_error_write());
    }
    Ok(())
}

/// Set the attributes alone.
fn set_attributes(handle: HANDLE, attributes: u32) -> io::Result<()> {
    let mut basic: FILE_BASIC_INFO = unsafe { core::mem::zeroed() };
    // Zero means "unchanged", so a file left without any says so by name.
    basic.FileAttributes = if attributes == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        attributes
    };
    set_basic_info(handle, &basic)
}

/// A read-only attribute taken off for one step. Dropping puts it back; [`Self::put_back`]
/// does the same and says whether it worked.
struct ReadOnlyLifted<'a> {
    handle: &'a HandleGuard,
    attributes: Option<u32>,
}

impl<'a> ReadOnlyLifted<'a> {
    /// `None` when the entry is not read-only. `handle` needs both attribute rights.
    fn from(handle: &'a HandleGuard) -> io::Result<Option<Self>> {
        let attributes = basic_info(handle.0)?.FileAttributes;
        if attributes & FILE_ATTRIBUTE_READONLY == 0 {
            return Ok(None);
        }
        set_attributes(handle.0, attributes & !FILE_ATTRIBUTE_READONLY)?;
        Ok(Some(ReadOnlyLifted {
            handle,
            attributes: Some(attributes),
        }))
    }

    fn put_back(mut self) -> io::Result<()> {
        match self.attributes.take() {
            Some(attributes) => set_attributes(self.handle.0, attributes),
            None => Ok(()),
        }
    }

    /// The entry is gone; there is nothing to put the attribute back on.
    fn forget(mut self) {
        self.attributes = None;
    }
}

impl Drop for ReadOnlyLifted<'_> {
    fn drop(&mut self) {
        if let Some(attributes) = self.attributes.take() {
            let _ = set_attributes(self.handle.0, attributes);
        }
    }
}

/// Open one entry with the given rights, sharing everything. `flags` decide whether
/// a link is opened as itself.
pub(super) fn open_shared(path: &Path, access: u32, flags: u32) -> io::Result<HandleGuard> {
    let name = to_wide(path);
    // SAFETY: null-terminated UTF-16 buffer outliving the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            core::ptr::null(),
            OPEN_EXISTING,
            flags,
            core::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io_error_from_last_error_write());
    }
    Ok(HandleGuard(handle))
}

/// Open a file and each of its named streams for writing, the primary stream first.
/// Sharing read and write lets concurrent readers and writers through; deletion is not
/// shared, so a concurrent removal cannot race the flush.
fn open_streams_for_write(path: &Path) -> io::Result<Vec<HandleGuard>> {
    let open = |name: &[u16]| {
        // SAFETY: null-terminated UTF-16 buffer outliving the call.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io_error_from_last_error_write());
        }
        Ok(HandleGuard(handle))
    };
    let name = to_wide(path);
    let mut handles = vec![open(&name)?];
    for stream in named_stream_names(handles[0].0)? {
        handles.push(open(&wide_with_suffix(&name, &stream))?);
    }
    Ok(handles)
}

/// Delete the entry an open handle holds, read-only or not. The handle needs DELETE
/// access, and the caller closes it at once: without POSIX semantics that close is
/// what takes the name away.
pub(super) fn delete_held(handle: HANDLE) -> io::Result<()> {
    let set_disposition = |class, info: *const c_void, size: usize| {
        // SAFETY: the caller's live handle, and a stack struct of the exact size.
        if unsafe { SetFileInformationByHandle(handle, class, info, size as u32) } != 0 {
            Ok(())
        } else {
            // SAFETY: immediately after the failing call.
            Err(unsafe { GetLastError() })
        }
    };
    // Preferred: the NAME goes at once while this handle stays open, so the removal
    // is keyed to this exact entry, not to whatever occupies the name afterwards.
    let posix = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    match set_disposition(
        FileDispositionInfoEx,
        core::ptr::addr_of!(posix).cast::<c_void>(),
        core::mem::size_of::<FILE_DISPOSITION_INFO_EX>(),
    ) {
        Ok(()) => return Ok(()),
        Err(
            ERROR_INVALID_PARAMETER
            | ERROR_INVALID_FUNCTION
            | ERROR_CALL_NOT_IMPLEMENTED
            | ERROR_NOT_SUPPORTED,
        ) => {}
        Err(code) => return Err(io_error_from_win32_write(code)),
    }
    // Plain delete-on-close refuses a read-only entry, so the attribute comes off
    // first, through a second handle to the same entry, and back on if the deletion
    // is refused all the same.
    // SAFETY: a live handle; attribute-only access needs no sharing.
    let reopened = unsafe {
        ReOpenFile(
            handle,
            FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    let attributes = (!reopened.is_null() && reopened != INVALID_HANDLE_VALUE)
        .then_some(reopened)
        .map(HandleGuard);
    let lifted = match &attributes {
        Some(handle) => ReadOnlyLifted::from(handle)?,
        None => None,
    };
    let plain = FILE_DISPOSITION_INFO { DeleteFile: 1u8 };
    set_disposition(
        FileDispositionInfo,
        core::ptr::addr_of!(plain).cast::<c_void>(),
        core::mem::size_of::<FILE_DISPOSITION_INFO>(),
    )
    .map_err(io_error_from_win32_write)?;
    if let Some(lifted) = lifted {
        lifted.forget();
    }
    Ok(())
}

/// The per-copy state the `CopyFile2` callback may touch. It lives on the
/// `copy_file` stack frame for the whole call; `CopyFile2` is synchronous and
/// documented to invoke the progress routine only on the calling thread
/// within the call, so the pointer passed to it cannot dangle and the fields
/// are accessed by one thread alone.
struct CopyContext<'a> {
    progress: &'a mut dyn CopyProgress,
    /// Set when the sink asked for a cancel (or panicked); read after
    /// `CopyFile2` returns, same thread, so a plain bool is enough.
    cancel_requested: bool,
    /// The file the source name held when the copy was asked for.
    expected_source: Option<FileIdentity>,
    /// Set when `CopyFile2` opened a different one: a link, or a file swapped in.
    source_swapped: bool,
    /// The destination, once its handle has answered.
    destination: Option<FileIdentity>,
    /// Where the line that names the destination goes.
    journals: &'a std::collections::BTreeMap<std::path::PathBuf, super::JournalFile>,
}

/// The `CopyFile2` progress routine. Panic guard: a panic in the sink must
/// not cross this FFI boundary; it is caught and becomes a cancel request.
unsafe extern "system" fn copy2_progress_routine(
    pmessage: *const COPYFILE2_MESSAGE,
    pvcallbackcontext: *const c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    match catch_unwind(AssertUnwindSafe(|| {
        dispatch_copy2_message(pmessage, pvcallbackcontext)
    })) {
        Ok(action) => action,
        Err(_) => {
            if !pvcallbackcontext.is_null() {
                // SAFETY: the context is the caller-stack `CopyContext` of the
                // synchronous CopyFile2 call in progress (see copy_file).
                unsafe {
                    (*(pvcallbackcontext as *mut CopyContext)).cancel_requested = true;
                }
            }
            COPYFILE2_PROGRESS_CANCEL
        }
    }
}

/// One callback message: report what the message carries, then give the sink
/// the control slot. No allocation, no formatting anywhere on this path.
fn dispatch_copy2_message(
    pmessage: *const COPYFILE2_MESSAGE,
    pvcallbackcontext: *const c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: CopyFile2 passes a valid message, valid only for the duration
    // of this callback; it is read, never kept.
    let message = unsafe { &*pmessage };
    // SAFETY: the context was created from `addr_of_mut!(context)` around the
    // synchronous CopyFile2 call on this same thread (see copy_file); the API
    // treats it as opaque, so exclusive access holds.
    let context = unsafe { &mut *(pvcallbackcontext as *mut CopyContext) };

    match message.Type {
        // The first stream is starting and the message carries both handles.
        // The destination's identity is reported BEFORE any progress report
        // (PLAN §5.4). If the identity query fails, nothing is reported: the
        // engine journals no DestIdentity and treats the copy as
        // unestablishable — honest, never guessed.
        COPYFILE2_CALLBACK_STREAM_STARTED => {
            let (source, destination) = unsafe {
                (
                    message.Info.StreamStarted.hSourceFile,
                    message.Info.StreamStarted.hDestinationFile,
                )
            };
            // CopyFile2 follows links. What it opened must be the very file the
            // caller named, or nothing is copied.
            if !source.is_null()
                && let (Some(expected), Some(opened)) =
                    (context.expected_source, identity_of_handle(source))
                && expected != opened
            {
                context.source_swapped = true;
                return COPYFILE2_PROGRESS_CANCEL;
            }
            if !destination.is_null()
                && let Some(identity) = identity_of_handle(destination)
            {
                let first = context.destination.replace(identity).is_none();
                context.progress.destination_identity(identity);
                // Before the first byte: a process that dies in the middle of the file
                // has said whose it is. This message comes again for a named stream,
                // whose handle belongs to the same file.
                if first && let Some(line) = context.progress.journal_line() {
                    let written = write_from_copy(context.journals, &line);
                    context.progress.journal_written(written);
                }
            }
        }
        // This SDK header has no COPYFILE2_CALLBACK_STREAM_PROGRESS message;
        // the copied/total figures ride the chunk-finished and stream-finished
        // messages. The totals run across every stream; the per-stream count
        // starts over at each one.
        COPYFILE2_CALLBACK_CHUNK_FINISHED => {
            let info = unsafe { &message.Info.ChunkFinished };
            context
                .progress
                .progress(info.uliTotalBytesTransferred, info.uliTotalFileSize);
        }
        COPYFILE2_CALLBACK_STREAM_FINISHED => {
            let info = unsafe { &message.Info.StreamFinished };
            context
                .progress
                .progress(info.uliTotalBytesTransferred, info.uliTotalFileSize);
        }
        _ => {}
    }
    // The control slot: every report lets the engine cancel (or continue).
    match context.progress.flow() {
        Flow::Continue => COPYFILE2_PROGRESS_CONTINUE,
        Flow::Cancel => {
            context.cancel_requested = true;
            COPYFILE2_PROGRESS_CANCEL
        }
    }
}

/// Give the copy at `destination` the creation time of the open `source`, as long as
/// the name still holds the file that was just written. Where the copy did not say which
/// file that is (no identities, or no stream was announced) the name has to do, but never
/// through a link.
fn keep_creation_time(
    source: HANDLE,
    destination: &Path,
    written: Option<FileIdentity>,
) -> io::Result<()> {
    let created = basic_info(source)?.CreationTime;
    let copy = open_shared(
        destination,
        FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
        FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    refuse_link(copy.0)?;
    if written.is_some() && identity_of_handle(copy.0) != written {
        return Err(io::Error::other("another file took the copy's name"));
    }
    let created = FILETIME {
        dwLowDateTime: created as u32,
        dwHighDateTime: (created >> 32) as u32,
    };
    // SAFETY: a handle with FILE_WRITE_ATTRIBUTES; the null times stay as they are.
    if unsafe { SetFileTime(copy.0, &created, core::ptr::null(), core::ptr::null()) } == 0 {
        return Err(io_error_from_last_error_write());
    }
    Ok(())
}

/// Write a `FILE_RENAME_INFO` onto `handle`, targeting `to`. The info struct
/// carries one `FileName` slot inline and the name continues it in memory, so
/// the buffer is laid out by field offsets (`offset_of!`, exact because every
/// field is at least 2-byte aligned). Returns the raw Win32 code on failure.
pub(super) fn set_rename_info(
    handle: HANDLE,
    to: &Path,
    replace_if_exists: bool,
) -> Result<(), u32> {
    let name = to_wide(to);
    // offset_of is correct here: the Windows layout of FILE_RENAME_INFO is
    // exactly this `#[repr(C)]` struct's layout.
    let name_slot = core::mem::offset_of!(FILE_RENAME_INFO, FileName) / 2;
    let replace: i32 = if replace_if_exists { 1 } else { 0 };
    // Zeroed slots: the padding after ReplaceIfExists and the null
    // RootDirectory need no explicit writes.
    let mut buffer = vec![0u16; name_slot + name.len()];
    // SAFETY: `buffer` is an owned, zeroed u16 allocation of exactly
    // name_slot + name.len() slots. Field bits are written as raw u16s at
    // their struct offsets; no Rust reference to the buffer as the struct is
    // ever formed, so its larger alignment is not violated, and the API reads
    // the buffer by its documented byte layout.
    unsafe {
        let slots = buffer.as_mut_ptr();
        core::ptr::copy_nonoverlapping(
            replace.to_ne_bytes().as_ptr().cast::<u16>(),
            slots,
            2, // ReplaceIfExists: BOOL (i32) at offset 0
        );
        // RootDirectory stays null (the slots up to FileNameLength are zero).
        let length_slot = core::mem::offset_of!(FILE_RENAME_INFO, FileNameLength) / 2;
        core::ptr::copy_nonoverlapping(
            ((name.len() * 2) as u32)
                .to_ne_bytes()
                .as_ptr()
                .cast::<u16>(),
            slots.add(length_slot),
            2, // FileNameLength: u32, in bytes, nul included
        );
        core::ptr::copy_nonoverlapping(name.as_ptr(), slots.add(name_slot), name.len());
        if SetFileInformationByHandle(
            handle,
            FileRenameInfo,
            buffer.as_ptr().cast::<c_void>(),
            (buffer.len() * 2) as u32,
        ) != 0
        {
            Ok(())
        } else {
            Err(GetLastError())
        }
    }
}

/// True when two paths differ only by ASCII/Unicode case (the shape of the
/// case-only rename a case-insensitive volume allows).
fn paths_differ_only_by_case(a: &Path, b: &Path) -> bool {
    a != b && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

impl WinFs {
    /// `Fs::create_dir`'s body (mod.rs's trait impl delegates here).
    pub(super) fn create_dir_impl(&mut self, path: &Path) -> io::Result<Option<FileIdentity>> {
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call; no security
        // attributes. Any existing entry — file or directory — fails with
        // ERROR_ALREADY_EXISTS, so nothing is ever replaced.
        if unsafe { CreateDirectoryW(name.as_ptr(), core::ptr::null()) } == 0 {
            return Err(io_error_from_last_error_write());
        }
        // The folder is there now, so a volume that cannot identify it (FAT, some
        // shares) is no failure.
        Ok(open_query_handle(path)
            .map(HandleGuard)
            .ok()
            .and_then(|guard| identity_of_handle(guard.0)))
    }

    /// `Fs::copy_file`'s body (mod.rs's trait impl delegates here).
    pub(super) fn copy_file_impl(
        &mut self,
        source: &Path,
        destination: &Path,
        progress: &mut dyn CopyProgress,
    ) -> io::Result<()> {
        // The name itself, held open for its attributes: a link is refused here, and
        // the copy below must open this very file.
        let named = HandleGuard(open_query_handle(source)?);
        refuse_link(named.0)?;
        let source_name = to_wide(source);
        let destination_name = to_wide(destination);
        let mut context = CopyContext {
            progress,
            cancel_requested: false,
            expected_source: identity_of_handle(named.0),
            source_swapped: false,
            destination: None,
            journals: &self.journals,
        };
        let parameters = COPYFILE2_EXTENDED_PARAMETERS {
            dwSize: core::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
            dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
            pfCancel: core::ptr::null_mut(),
            pProgressRoutine: Some(copy2_progress_routine),
            // SAFETY: points at the stack-local `context` above, which lives
            // for the whole call below; CopyFile2 is synchronous and invokes
            // the progress routine only within the call, so it cannot dangle.
            pvCallbackContext: core::ptr::addr_of_mut!(context).cast::<c_void>(),
        };
        // SAFETY: both path buffers are null-terminated UTF-16 and outlive the
        // call; the extended parameters point at stack locals that outlive it
        // too. `COPY_FILE_FAIL_IF_EXISTS` makes an occupied destination fail
        // instead of replacing.
        let result =
            unsafe { CopyFile2(source_name.as_ptr(), destination_name.as_ptr(), &parameters) };
        if context.source_swapped {
            return Err(io::Error::other(
                "another file took the source's name; nothing was copied",
            ));
        }
        if context.cancel_requested {
            // CopyFile2 deleted the partial destination itself before
            // returning; report an interruption so the engine's cancelled
            // path recognises the shape.
            return Err(io::Error::new(io::ErrorKind::Interrupted, "copy cancelled"));
        }
        if result < 0 {
            return Err(io_error_from_hresult(result));
        }
        // CopyFile2 keeps the modified date and stamps a new creation time.
        if let Err(error) = keep_creation_time(named.0, destination, context.destination) {
            context
                .progress
                .lost(&format!("the copy did not keep its creation date: {error}"));
        }
        Ok(())
    }

    /// `Fs::rename_noreplace`'s body (mod.rs's trait impl delegates here).
    pub(super) fn rename_noreplace_impl(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.rename_with(from, to, 0, Patience::None)
    }

    /// `Fs::rename_durably`'s body: the same through a handle that writes through. See the
    /// module documentation for what that is known to do.
    pub(super) fn rename_durably_impl(
        &mut self,
        from: &Path,
        to: &Path,
        patience: Patience,
    ) -> io::Result<()> {
        let through = FILE_FLAG_WRITE_THROUGH | FILE_FLAG_NO_BUFFERING;
        self.rename_with(from, to, through, patience)
    }

    fn rename_with(
        &mut self,
        from: &Path,
        to: &Path,
        flags: u32,
        patience: Patience,
    ) -> io::Result<()> {
        let from_name = to_wide(from);
        let open = || {
            // SAFETY: null-terminated UTF-16 buffer outliving the call; DELETE
            // access is what a rename needs, FILE_FLAG_BACKUP_SEMANTICS makes the
            // same open work for directories, and FILE_FLAG_OPEN_REPARSE_POINT
            // renames a link itself instead of what it points at.
            let handle = unsafe {
                CreateFileW(
                    from_name.as_ptr(),
                    DELETE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    core::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | flags,
                    core::ptr::null_mut(),
                )
            };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                // SAFETY: no pointers; read right after the call that failed.
                Err(unsafe { GetLastError() })
            } else {
                Ok(handle)
            }
        };
        let opened = match patience {
            Patience::None => open(),
            Patience::ForAMoment => patiently(std::thread::sleep, open),
        };
        let handle = opened.map_err(io_error_from_win32_write)?;
        let guard = HandleGuard(handle);

        match set_rename_info(guard.0, to, false) {
            Ok(()) => Ok(()),
            Err(ERROR_FILE_EXISTS) | Err(ERROR_ALREADY_EXISTS) => {
                // The carve-out: a case-only rename of the same entry on an
                // insensitive volume. On a case-sensitive directory the target
                // name is genuinely free, so this branch is unreachable there;
                // the identity equality below is exactly the proof that the
                // volume folded the two names onto one entry.
                if paths_differ_only_by_case(from, to)
                    && let Ok(target_guard) = open_query_handle(to).map(HandleGuard)
                    && let (Some(source_identity), Some(target_identity)) = (
                        identity_of_handle(guard.0),
                        identity_of_handle(target_guard.0),
                    )
                    && source_identity == target_identity
                {
                    // The "existing" target is our own source under its folded
                    // name: replacing it can only replace the file with itself.
                    match set_rename_info(guard.0, to, true) {
                        Ok(()) => Ok(()),
                        Err(code) => Err(io_error_from_win32_write(code)),
                    }
                } else {
                    Err(io_error_from_win32_write(ERROR_ALREADY_EXISTS))
                }
            }
            Err(code) => Err(io_error_from_win32_write(code)),
        }
    }

    /// `Fs::flush`'s body (mod.rs's trait impl delegates here): a CHECKED
    /// `FlushFileBuffers`, the §5.4 pin.
    pub(super) fn flush_impl(&mut self, path: &Path) -> io::Result<()> {
        let handles = match open_streams_for_write(path) {
            Ok(handles) => handles,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                // Windows gives no write access to a read-only file, not even for a
                // flush. An open handle keeps the access it was given, so the
                // attribute goes back before anything else happens.
                let attributes = open_shared(
                    path,
                    FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                )?;
                refuse_link(attributes.0)?;
                let Some(lifted) = ReadOnlyLifted::from(&attributes)? else {
                    return Err(error); // denied for another reason
                };
                let opened = open_streams_for_write(path);
                lifted.put_back()?;
                opened?
            }
            Err(error) => return Err(error),
        };
        // The primary stream comes first, and every named one belongs to it.
        refuse_followed_link(path, handles[0].0)?;
        for handle in &handles {
            // SAFETY: a valid file handle opened above.
            if unsafe { FlushFileBuffers(handle.0) } == 0 {
                return Err(io_error_from_last_error_write());
            }
        }
        Ok(())
    }

    /// `Fs::hold`'s body (mod.rs's trait impl delegates here). Open the file
    /// sharing READ ONLY: while the hold stands, no other handle can be
    /// opened for writing, truncation or deletion — readers keep reading. The
    /// handle lives in `self.holds` until `remove_via`, `release_hold` or Drop. It is
    /// the hold: where the volume gives files no identity, what is read and deleted
    /// under it is still this one file.
    pub(super) fn hold_impl(&mut self, path: &Path) -> io::Result<Hold> {
        self.hold_with(path, GENERIC_READ | DELETE)
    }

    /// `Fs::hold_to_read`'s body: the same without the right to delete, so that
    /// everything that opens the file to read it still can, `CopyFile2` included, whether or
    /// not it shares deletion.
    pub(super) fn hold_to_read_impl(&mut self, path: &Path) -> io::Result<Hold> {
        self.hold_with(path, GENERIC_READ)
    }

    fn hold_with(&mut self, path: &Path, access: u32) -> io::Result<Hold> {
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call.
        // FILE_SHARE_READ only is the hold's whole point: no writer and no deleter
        // while it stands.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_READ,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io_error_from_last_error_write());
        }
        let guard = HandleGuard(handle);
        refuse_followed_link(path, guard.0)?;
        let identity = identity_of_handle(guard.0);
        let id = self.next_hold;
        self.next_hold += 1;
        // The handle's ownership moves into the map; the guard must not close
        // it on the way out.
        self.holds.insert(id, super::HeldFile { handle: guard.0 });
        core::mem::forget(guard);
        Ok(Hold { identity, id })
    }

    /// `Fs::remove_via`'s body (mod.rs's trait impl delegates here).
    pub(super) fn remove_via_impl(&mut self, hold: &Hold) -> io::Result<()> {
        // Through the handle, never by name: a different file that took the name in
        // the meantime cannot be deleted instead.
        let handle = match self.holds.get(&hold.id) {
            Some(held) => held.handle, // HANDLE is Copy; the borrow ends here
            None => {
                // The hold is gone: already consumed by remove_via, released,
                // or lost to a crash. The fake errors the same way.
                return Err(io::Error::new(io::ErrorKind::NotFound, "the hold is gone"));
            }
        };

        // A failure (a reader elsewhere without share-delete, and so on) keeps the
        // file, its name and its hold.
        delete_held(handle)?;
        self.close_and_drop_hold(hold.id);
        Ok(())
    }

    /// `Fs::release_hold`'s body (mod.rs's trait impl delegates here).
    pub(super) fn release_hold_impl(&mut self, hold: Hold) {
        // Idempotent by contract: a hold consumed by remove_via, lost to a
        // crash, or released twice is a no-op, not an error.
        self.close_and_drop_hold(hold.id);
    }

    /// `Fs::remove_dir_if_empty`'s body (mod.rs's trait impl delegates here).
    /// Windows refuses a directory with anything in it, and the child survives.
    pub(super) fn remove_dir_if_empty_impl(&mut self, path: &Path) -> io::Result<()> {
        let guard = open_shared(
            path,
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?;
        require_directory(guard.0)?;
        delete_held(guard.0)
        // The guard closes here, which completes a deletion without POSIX semantics.
    }

    /// `Fs::set_dir_info`'s body (mod.rs's trait impl delegates here).
    pub(super) fn set_dir_info_impl(
        &mut self,
        path: &Path,
        times: Times,
        attrs: Attrs,
    ) -> io::Result<()> {
        let guard = open_shared(
            path,
            FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?;
        require_directory(guard.0)?;
        let mut basic = basic_info(guard.0)?;
        for (attr, bit) in [
            (Attrs::READONLY, FILE_ATTRIBUTE_READONLY),
            (Attrs::HIDDEN, FILE_ATTRIBUTE_HIDDEN),
            (Attrs::SYSTEM, FILE_ATTRIBUTE_SYSTEM),
        ] {
            if attrs.contains(attr) {
                basic.FileAttributes |= bit;
            } else {
                basic.FileAttributes &= !bit;
            }
        }
        basic.CreationTime = unix_seconds_to_filetime_ticks(times.created);
        basic.LastWriteTime = unix_seconds_to_filetime_ticks(times.modified);
        // Zero leaves the other two to Windows.
        basic.LastAccessTime = 0;
        basic.ChangeTime = 0;
        set_basic_info(guard.0, &basic)
    }
}

/// Refuse a link or a file where a directory of our own is expected.
fn require_directory(handle: HANDLE) -> io::Result<()> {
    let attributes = basic_info(handle)?.FileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(link_refused());
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::Error::from(io::ErrorKind::NotADirectory));
    }
    Ok(())
}

impl WinFs {
    /// Close one held handle and remove it from the table — the shared tail
    /// of `remove_via` (success paths) and `release_hold` (always).
    fn close_and_drop_hold(&mut self, id: u64) {
        if let Some(held) = self.holds.remove(&id) {
            // SAFETY: the held handle came from CreateFileW in `hold` and this
            // is its only close.
            unsafe { CloseHandle(held.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::reads::filetime_to_unix_seconds;
    use mdfile_core::ops::{Fs, VolumeId};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Storage::FileSystem::GetFileTime;

    /// A fresh temp directory per test, removed on drop. Local NTFS system
    /// drive only; nothing outside it is touched or asserted.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("mdfile_win_t3_{}_{}", std::process::id(), name));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("fixture dir");
            Fixture(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A test-side identity query through its own open, so hold/remove tests
    /// assert against the real file, not the adapter's bookkeeping.
    fn identity_at_path(path: &Path) -> FileIdentity {
        let guard = HandleGuard(open_query_handle(path).expect("open to identify"));
        identity_of_handle(guard.0).expect("test identity query")
    }

    /// Try to open a path for writing with full sharing. Ok on success (the
    /// handle is closed), Err with the raw Win32 code on failure.
    fn try_open_for_write(path: &Path) -> Result<(), u32> {
        let name = to_wide(path);
        // SAFETY: test-only open of a fixture path; the handle, when valid, is
        // closed before returning.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            // SAFETY: the immediately preceding failing Win32 call set the slot.
            return Err(unsafe { GetLastError() });
        }
        // SAFETY: the open succeeded and this is the only close.
        unsafe { CloseHandle(handle) };
        Ok(())
    }

    /// (created, modified) of a directory as Unix whole seconds, queried
    /// through its own open.
    fn dir_times(path: &Path) -> (i64, i64) {
        let name = to_wide(path);
        // SAFETY: test-only open of a fixture path; closed below.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                core::ptr::null_mut(),
            )
        };
        assert!(handle != INVALID_HANDLE_VALUE && !handle.is_null());
        let mut created = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut modified = created;
        // SAFETY: valid handle and plain stack outputs.
        let ok = unsafe { GetFileTime(handle, &mut created, core::ptr::null_mut(), &mut modified) };
        assert!(ok != 0);
        // SAFETY: the only close of the handle opened above.
        unsafe { CloseHandle(handle) };
        let to_unix = |f: FILETIME| -> i64 {
            filetime_to_unix_seconds(
                ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as i64,
            )
        };
        (to_unix(created), to_unix(modified))
    }

    /// One megabyte of chunked, recognizable content.
    fn pattern_mib() -> Vec<u8> {
        let mut content = vec![0u8; 1024 * 1024];
        for (i, byte) in content.iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }
        content
    }

    /// A probe recorder: logs the call order so the identity-before-progress
    /// pin can be asserted.
    #[derive(Default)]
    struct Recorder {
        events: Vec<&'static str>,
        identity: Option<FileIdentity>,
        last_progress: Option<(u64, u64)>,
    }

    impl CopyProgress for Recorder {
        fn destination_identity(&mut self, identity: FileIdentity) {
            self.events.push("identity");
            self.identity = Some(identity);
        }

        fn progress(&mut self, copied: u64, total: u64) {
            self.events.push("progress");
            self.last_progress = Some((copied, total));
        }

        fn flow(&mut self) -> Flow {
            Flow::Continue
        }
    }

    /// Cancels from the first flow() consulted after the first progress
    /// report — the partial destination certainly exists by then.
    struct CancelAfterFirstProgress {
        progressed: usize,
    }

    impl CopyProgress for CancelAfterFirstProgress {
        fn progress(&mut self, _copied: u64, _total: u64) {
            self.progressed += 1;
        }

        fn flow(&mut self) -> Flow {
            if self.progressed >= 1 {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }

    #[test]
    fn create_dir_creates_and_returns_identity() {
        let fixture = Fixture::new("create_dir_ok");
        let dir = fixture.path().join("fresh");
        let mut fs = WinFs::new();
        let identity = fs.create_dir(&dir).expect("create");
        assert!(dir.is_dir());
        assert_eq!(identity, Some(identity_at_path(&dir)));
    }

    #[test]
    fn create_dir_twice_is_already_exists() {
        let fixture = Fixture::new("create_dir_twice");
        let dir = fixture.path().join("twice");
        let mut fs = WinFs::new();
        fs.create_dir(&dir).expect("first create");
        let error = fs.create_dir(&dir).expect_err("second create");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn create_dir_over_a_file_is_already_exists() {
        let fixture = Fixture::new("create_dir_over_file");
        let file = fixture.path().join("occupied");
        std::fs::write(&file, b"x").unwrap();
        let mut fs = WinFs::new();
        let error = fs.create_dir(&file).expect_err("create over a file");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
    }

    #[test]
    fn create_dir_missing_parent_is_not_found() {
        let fixture = Fixture::new("create_dir_no_parent");
        let dir = fixture.path().join("no-such-parent").join("child");
        let mut fs = WinFs::new();
        let error = fs.create_dir(&dir).expect_err("missing parent");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn copy_file_copies_bytes_and_reports_identity_before_progress() {
        let fixture = Fixture::new("copy_ok");
        let source = fixture.path().join("source.bin");
        let destination = fixture.path().join("dest.bin");
        std::fs::write(&source, pattern_mib()).unwrap();
        let mut fs = WinFs::new();
        let mut recorder = Recorder::default();
        fs.copy_file(&source, &destination, &mut recorder)
            .expect("copy");
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            std::fs::read(&source).unwrap(),
            "destination bytes equal source"
        );
        let identity_first = recorder
            .events
            .iter()
            .position(|e| *e == "identity")
            .expect("identity reported");
        let progress_first = recorder
            .events
            .iter()
            .position(|e| *e == "progress")
            .expect("progress reported");
        assert!(
            identity_first < progress_first,
            "destination identity reported before the first progress report"
        );
        assert_eq!(
            recorder.identity,
            Some(identity_at_path(&destination)),
            "identity comes from the destination handle"
        );
    }

    #[test]
    fn copy_file_progress_reaches_full_size() {
        let fixture = Fixture::new("copy_progress");
        let source = fixture.path().join("source.bin");
        let destination = fixture.path().join("dest.bin");
        let content = pattern_mib();
        std::fs::write(&source, &content).unwrap();
        let mut fs = WinFs::new();
        let mut recorder = Recorder::default();
        fs.copy_file(&source, &destination, &mut recorder)
            .expect("copy");
        let (copied, total) = recorder.last_progress.expect("at least one report");
        assert_eq!(total as usize, content.len(), "total is the source size");
        assert_eq!(copied, total, "the last report reaches the full size");
    }

    #[test]
    fn copy_file_destination_taken_leaves_original_untouched() {
        let fixture = Fixture::new("copy_taken");
        let source = fixture.path().join("source.bin");
        let other = fixture.path().join("other.bin");
        let destination = fixture.path().join("dest.bin");
        std::fs::write(&source, b"original dest").unwrap();
        std::fs::write(&other, b"other content").unwrap();
        let mut fs = WinFs::new();
        let mut sink = Recorder::default();
        fs.copy_file(&source, &destination, &mut sink)
            .expect("first copy");
        let mut sink = Recorder::default();
        let error = fs
            .copy_file(&other, &destination, &mut sink)
            .expect_err("second copy must not replace");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"original dest",
            "the original destination is untouched"
        );
    }

    #[test]
    fn copy_file_missing_source_is_not_found() {
        let fixture = Fixture::new("copy_missing");
        let source = fixture.path().join("no-such-source.bin");
        let destination = fixture.path().join("dest.bin");
        let mut fs = WinFs::new();
        let mut sink = Recorder::default();
        let error = fs
            .copy_file(&source, &destination, &mut sink)
            .expect_err("missing source");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(std::fs::metadata(&destination).is_err());
    }

    #[test]
    fn copy_cancel_deletes_the_partial_destination() {
        let fixture = Fixture::new("copy_cancel");
        let source = fixture.path().join("source.bin");
        let destination = fixture.path().join("dest.bin");
        std::fs::write(&source, pattern_mib()).unwrap();
        let mut fs = WinFs::new();
        let mut canceller = CancelAfterFirstProgress { progressed: 0 };
        let error = fs
            .copy_file(&source, &destination, &mut canceller)
            .expect_err("cancelled copy");
        assert_eq!(
            error.kind(),
            io::ErrorKind::Interrupted,
            "a cancel reads as an interruption"
        );
        assert!(
            std::fs::metadata(&destination).is_err(),
            "CopyFile2 deleted the partial destination"
        );
    }

    #[test]
    fn a_file_in_use_is_waited_for_and_never_forced() {
        // Free again after so many tries, with what they wait in between.
        for (busy, waited, freed) in [(0, 0, true), (2, 50, true), (3, 150, true), (4, 150, false)]
        {
            let mut tries = 0;
            let mut slept = Duration::ZERO;
            let ended = patiently(
                |pause| slept += pause,
                || {
                    tries += 1;
                    if tries > busy {
                        Ok(tries)
                    } else {
                        Err(ERROR_SHARING_VIOLATION)
                    }
                },
            );
            assert_eq!(ended.is_ok(), freed, "busy for {busy}");
            assert_eq!(slept, Duration::from_millis(waited), "busy for {busy}");
        }
        // Another failure is final.
        let mut tries = 0;
        let ended: Result<(), u32> = patiently(
            |_| unreachable!(),
            || {
                tries += 1;
                Err(ERROR_ALREADY_EXISTS)
            },
        );
        assert_eq!((ended, tries), (Err(ERROR_ALREADY_EXISTS), 1));
    }

    #[test]
    fn rename_noreplace_renames_a_file() {
        let fixture = Fixture::new("rename_ok");
        let from = fixture.path().join("a.txt");
        let to = fixture.path().join("b.txt");
        std::fs::write(&from, b"payload").unwrap();
        let mut fs = WinFs::new();
        fs.rename_noreplace(&from, &to).expect("rename");
        assert!(std::fs::metadata(&from).is_err());
        assert_eq!(std::fs::read(&to).unwrap(), b"payload");
    }

    #[test]
    fn rename_noreplace_target_taken_keeps_both_files() {
        let fixture = Fixture::new("rename_taken");
        let from = fixture.path().join("a.txt");
        let to = fixture.path().join("b.txt");
        std::fs::write(&from, b"from content").unwrap();
        std::fs::write(&to, b"to content").unwrap();
        let mut fs = WinFs::new();
        let error = fs
            .rename_noreplace(&from, &to)
            .expect_err("occupied target");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&from).unwrap(), b"from content");
        assert_eq!(std::fs::read(&to).unwrap(), b"to content");
    }

    #[test]
    fn rename_noreplace_case_only_rename_succeeds() {
        let fixture = Fixture::new("rename_case");
        let from = fixture.path().join("a.txt");
        let to = fixture.path().join("A.TXT");
        std::fs::write(&from, b"same file").unwrap();
        let mut fs = WinFs::new();
        fs.rename_noreplace(&from, &to).expect("case-only rename");
        assert_eq!(
            std::fs::read(&to).unwrap(),
            b"same file",
            "the entry kept its content"
        );
        let renamed = fixture.path().read_dir().unwrap().next().unwrap().unwrap();
        assert_eq!(renamed.file_name(), "A.TXT", "the name changed case");
    }

    #[test]
    fn rename_noreplace_renames_a_directory() {
        let fixture = Fixture::new("rename_dir");
        let from = fixture.path().join("olddir");
        let to = fixture.path().join("newdir");
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("inside.txt"), b"inner").unwrap();
        let mut fs = WinFs::new();
        fs.rename_noreplace(&from, &to).expect("directory rename");
        assert!(std::fs::metadata(&from).is_err());
        assert_eq!(std::fs::read(to.join("inside.txt")).unwrap(), b"inner");
    }

    /// The flags of a durable rename suit everything that is renamed.
    #[test]
    fn rename_durably_renames_files_and_folders() {
        for patience in [Patience::None, Patience::ForAMoment] {
            let fixture = Fixture::new("rename_durably");
            let at = |name: &str| fixture.path().join(name);
            std::fs::write(at("a.txt"), b"payload").unwrap();
            std::fs::write(at("only.txt"), b"to read").unwrap();
            let mut attributes = std::fs::metadata(at("only.txt")).unwrap().permissions();
            attributes.set_readonly(true);
            std::fs::set_permissions(at("only.txt"), attributes.clone()).unwrap();
            std::fs::create_dir(at("dir")).unwrap();
            std::fs::write(at("dir").join("inside.txt"), b"inner").unwrap();
            let mut fs = WinFs::new();
            for (from, to) in [("a.txt", "A.txt"), ("only.txt", "b.txt"), ("dir", "folder")] {
                fs.rename_durably(&at(from), &at(to), patience).expect(from);
            }
            assert_eq!(std::fs::read(at("b.txt")).unwrap(), b"to read");
            assert_eq!(
                std::fs::read(at("folder").join("inside.txt")).unwrap(),
                b"inner"
            );
            let taken = fs.rename_durably(&at("A.txt"), &at("b.txt"), patience);
            assert_eq!(taken.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(at("A.txt")).unwrap(), b"payload");
            #[allow(clippy::permissions_set_readonly_false)]
            attributes.set_readonly(false);
            std::fs::set_permissions(at("b.txt"), attributes).unwrap();
        }
    }

    /// A file that stays in use costs a plain rename no time.
    #[test]
    fn only_a_patient_rename_waits_for_a_file_in_use() {
        let fixture = Fixture::new("rename_in_use");
        let (from, to) = (fixture.path().join("a.txt"), fixture.path().join("b.txt"));
        std::fs::write(&from, b"payload").unwrap();
        let mut fs = WinFs::new();
        let hold = fs.hold_to_read(&from).unwrap();
        let waited: Duration = SCANNED.iter().sum();
        let mut timed = |patience: Option<Patience>| {
            let start = std::time::Instant::now();
            let renamed = match patience {
                None => fs.rename_noreplace(&from, &to),
                Some(patience) => fs.rename_durably(&from, &to, patience),
            };
            assert!(renamed.is_err());
            start.elapsed()
        };
        assert!(timed(Some(Patience::ForAMoment)) >= waited);
        assert!(timed(None) < waited);
        assert!(timed(Some(Patience::None)) < waited);
        fs.release_hold(hold);
        fs.rename_noreplace(&from, &to).unwrap();
    }

    #[test]
    fn rename_noreplace_missing_source_is_not_found() {
        let fixture = Fixture::new("rename_missing");
        let from = fixture.path().join("no-such.txt");
        let to = fixture.path().join("b.txt");
        let mut fs = WinFs::new();
        let error = fs.rename_noreplace(&from, &to).expect_err("missing source");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn flush_a_written_file_is_ok() {
        let fixture = Fixture::new("flush_ok");
        let file = fixture.path().join("written.txt");
        std::fs::write(&file, b"to push to the device").unwrap();
        let mut fs = WinFs::new();
        fs.flush(&file).expect("flush");
    }

    #[test]
    fn flush_missing_path_is_not_found() {
        let fixture = Fixture::new("flush_missing");
        let file = fixture.path().join("no-such.txt");
        let mut fs = WinFs::new();
        let error = fs.flush(&file).expect_err("missing path");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn hold_blocks_writes_until_released() {
        let fixture = Fixture::new("hold_blocks");
        let file = fixture.path().join("held.txt");
        std::fs::write(&file, b"held content").unwrap();
        let mut fs = WinFs::new();
        let hold = fs.hold(&file).expect("hold");
        assert_eq!(hold.identity, Some(identity_at_path(&file)));
        // While the hold stands, a write-open fails with a sharing violation:
        // the hold's handle shares read only.
        let violation = try_open_for_write(&file).expect_err("blocked while held");
        assert_eq!(violation, ERROR_SHARING_VIOLATION);
        // Readers keep reading.
        assert_eq!(std::fs::read(&file).unwrap(), b"held content");
        fs.release_hold(hold);
        try_open_for_write(&file).expect("writable again after release");
    }

    /// The engine copies and hashes a source while it holds it.
    #[test]
    fn a_file_held_to_read_is_copied_and_not_changed() {
        let fixture = Fixture::new("hold_to_read");
        let (source, copy) = (fixture.path().join("a.txt"), fixture.path().join("b.txt"));
        std::fs::write(&source, b"held").expect("the source");
        let mut fs = WinFs::new();
        let hold = fs.hold_to_read(&source).expect("the hold");
        assert_eq!(hold.identity, Some(identity_at_path(&source)));
        fs.copy_file(&source, &copy, &mut Recorder::default())
            .expect("the copy opens the held file");
        assert_eq!(
            fs.fingerprint(&source).expect("the source reads"),
            fs.fingerprint(&copy).expect("the copy reads")
        );
        assert_eq!(try_open_for_write(&source), Err(ERROR_SHARING_VIOLATION));
        std::fs::remove_file(&source).expect_err("nobody deletes it");
        fs.hold(&source).expect_err("nor does the engine, yet");
        fs.release_hold(hold);
        assert_eq!(try_open_for_write(&source), Ok(()));

        // One that is being written to is not held.
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&source)
            .expect("another program");
        fs.hold_to_read(&source).expect_err("it is in use");
        drop(writer);
        let hold = fs.hold_to_read(&source).expect("it is free again");
        fs.release_hold(hold);
    }

    /// The line that names the destination is in the journal before the first byte is
    /// copied.
    #[test]
    fn a_copy_writes_its_journal_line_first() {
        struct Named {
            journal: PathBuf,
            flush: bool,
            events: Vec<&'static str>,
        }
        impl CopyProgress for Named {
            fn destination_identity(&mut self, _identity: FileIdentity) {
                self.events.push("identity");
            }
            fn journal_line(&mut self) -> Option<mdfile_core::ops::JournalLine> {
                self.events.push("line");
                Some(mdfile_core::ops::JournalLine {
                    path: self.journal.clone(),
                    bytes: b"whose it is\n".to_vec(),
                    flush: self.flush,
                })
            }
            fn journal_written(&mut self, result: io::Result<()>) {
                self.events
                    .push(if result.is_ok() { "written" } else { "failed" });
            }
            fn progress(&mut self, _copied: u64, _total: u64) {
                self.events.push("progress");
            }
        }
        let fixture = Fixture::new("journal_line");
        let source = fixture.path().join("a.txt");
        std::fs::write(&source, b"content").expect("the source");
        std::fs::write(fixture.path().join("a.txt:more"), b"stream").expect("a stream");
        let journal = fixture.path().join("job.journal");
        let mut fs = WinFs::new();
        fs.journal_open(&journal).expect("the journal");
        for (flush, name) in [(false, "b.txt"), (true, "c.txt")] {
            let mut named = Named {
                journal: journal.clone(),
                flush,
                events: Vec::new(),
            };
            fs.copy_file(&source, &fixture.path().join(name), &mut named)
                .expect("the copy");
            assert_eq!(named.events[..3], ["identity", "line", "written"]);
            let lines = named.events.iter().filter(|event| **event == "line");
            assert_eq!(lines.count(), 1, "{:?}", named.events);
        }
        assert_eq!(
            fs.journal_read(&journal).expect("it reads"),
            vec![b"whose it is\n".to_vec(); 2]
        );
        let mut named = Named {
            journal: fixture.path().join("no.journal"),
            flush: false,
            events: Vec::new(),
        };
        fs.copy_file(&source, &fixture.path().join("d.txt"), &mut named)
            .expect("the engine decides what a failed line means");
        assert!(named.events.contains(&"failed"));
    }

    #[test]
    fn remove_via_deletes_by_identity_not_name() {
        let fixture = Fixture::new("remove_via_identity");
        let file = fixture.path().join("doomed.txt");
        std::fs::write(&file, b"the original").unwrap();
        let mut fs = WinFs::new();
        let hold = fs.hold(&file).expect("hold");
        fs.remove_via(&hold).expect("remove through the hold");
        assert!(
            std::fs::metadata(&file).is_err(),
            "the held file's name is gone"
        );
        // A different file takes the name afterwards.
        std::fs::write(&file, b"a different file").unwrap();
        // The old hold must not delete the newcomer: deletion is by identity.
        let error = fs.remove_via(&hold).expect_err("the hold is gone");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"a different file",
            "the file that took the name survives"
        );
        // Releasing a consumed hold is a no-op.
        fs.release_hold(hold);
    }

    #[test]
    fn remove_via_with_fabricated_hold_is_not_found() {
        let fixture = Fixture::new("remove_via_fabricated");
        let file = fixture.path().join("real.txt");
        std::fs::write(&file, b"real").unwrap();
        let fabricated = Hold {
            identity: Some(FileIdentity {
                volume: VolumeId(0x1234_5678),
                file: 0xDEAD_BEEF_CAFE_F00D_0000_0000_0000_0001,
            }),
            id: 77,
        };
        let mut fs = WinFs::new();
        let error = fs.remove_via(&fabricated).expect_err("made-up identity");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(std::fs::read(&file).unwrap(), b"real", "never by name");
    }

    #[test]
    fn release_hold_is_idempotent() {
        let fixture = Fixture::new("release_idempotent");
        let file = fixture.path().join("held.txt");
        std::fs::write(&file, b"content").unwrap();
        let mut fs = WinFs::new();
        let hold = fs.hold(&file).expect("hold");
        fs.release_hold(hold.clone());
        fs.release_hold(hold); // a double release: no panic, no effect
        try_open_for_write(&file).expect("released");
    }

    #[test]
    fn hold_missing_path_is_not_found() {
        let fixture = Fixture::new("hold_missing");
        let file = fixture.path().join("no-such.txt");
        let mut fs = WinFs::new();
        let error = fs.hold(&file).expect_err("missing path");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn dropping_winfs_releases_holds() {
        let fixture = Fixture::new("drop_releases");
        let file = fixture.path().join("held.txt");
        std::fs::write(&file, b"content").unwrap();
        {
            let mut fs = WinFs::new();
            fs.hold(&file).expect("hold");
            // `fs` drops here without a release.
        }
        try_open_for_write(&file).expect("Drop closed the hold's handle");
    }

    #[test]
    fn remove_dir_if_empty_removes_empty() {
        let fixture = Fixture::new("rmdir_empty");
        let dir = fixture.path().join("empty-dir");
        std::fs::create_dir(&dir).unwrap();
        let mut fs = WinFs::new();
        fs.remove_dir_if_empty(&dir).expect("empty dir removed");
        assert!(std::fs::metadata(&dir).is_err());
    }

    #[test]
    fn remove_dir_if_empty_non_empty_is_directory_not_empty() {
        let fixture = Fixture::new("rmdir_full");
        let dir = fixture.path().join("full-dir");
        std::fs::create_dir(&dir).unwrap();
        let child = dir.join("child.txt");
        std::fs::write(&child, b"survivor").unwrap();
        let mut fs = WinFs::new();
        let error = fs.remove_dir_if_empty(&dir).expect_err("non-empty");
        assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty);
        assert_eq!(
            std::fs::read(&child).unwrap(),
            b"survivor",
            "the child survives"
        );
    }

    #[test]
    fn remove_dir_if_empty_missing_is_not_found() {
        let fixture = Fixture::new("rmdir_missing");
        let dir = fixture.path().join("no-such-dir");
        let mut fs = WinFs::new();
        let error = fs.remove_dir_if_empty(&dir).expect_err("already gone");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn set_dir_info_applies_times_and_attributes() {
        let fixture = Fixture::new("dir_times");
        let dir = fixture.path().join("when");
        std::fs::create_dir(&dir).unwrap();
        let times = Times {
            created: 1_700_000_000,
            modified: 1_700_012_345,
        };
        let mut fs = WinFs::new();
        fs.set_dir_info(&dir, times, Attrs::HIDDEN.union(Attrs::READONLY))
            .expect("apply times and attributes");
        let (created, modified) = dir_times(&dir);
        assert!(
            (created - times.created).abs() <= 1,
            "created {created} vs requested {}",
            times.created
        );
        assert!(
            (modified - times.modified).abs() <= 1,
            "modified {modified} vs requested {}",
            times.modified
        );
    }
}
