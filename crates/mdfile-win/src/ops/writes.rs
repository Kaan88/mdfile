//! The write surface of the real Windows adapter (M3 task 3, PLAN §9 task 3):
//! `create_dir`, `copy_file` (`CopyFile2` with its callback), `rename_noreplace`,
//! `flush` (checked `FlushFileBuffers`), `hold`/`remove_via`/`release_hold`
//! (`CreateFileW` handles sharing read only, deletion by identity),
//! `remove_dir_if_empty` and `set_dir_times` — one `impl Fs for WinFs` block,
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
//!   [`CopyProgress::progress`](mdfile_core::ops::CopyProgress::progress)
//!   verbatim — the callback does no allocation, no formatting, no journal
//!   write, no UI message (the §5.4 house pin).
//! - The destination's identity is reported BEFORE any progress report (the
//!   §5.4 pin): the `COPYFILE2_CALLBACK_STREAM_STARTED` message carries the
//!   destination handle `CopyFile2` opened, and its `FileIdInfo` answer goes
//!   to `destination_identity` first. If that query fails, nothing is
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
//! # Honest gaps
//!
//! - Security descriptors are not copied: `CopyFile2` does not carry them and
//!   the `Fs` contract says so.
//! - POSIX-semantics deletion (`FILE_DISPOSITION_INFO_EX`) needs Windows 10
//!   1709+; older systems refuse it with `ERROR_INVALID_PARAMETER` or
//!   `ERROR_INVALID_FUNCTION`. The fallback is plain delete-on-close, whose
//!   delete lands at the close `remove_via` performs immediately after — the
//!   name is gone when the call returns, the same visible contract. The
//!   fallback path is kept explicit, never hidden.
//! - A cross-volume rename is refused with a plain error (`io::Error::other`);
//!   the engine never plans one, and Windows' `ERROR_NOT_SAME_DEVICE` would
//!   carry no engine-meaningful kind.
//! - `flush` opens the file for `GENERIC_WRITE` because `FlushFileBuffers`
//!   requires write or append access; a readonly file therefore cannot be
//!   flushed and the open failure is reported honestly rather than swallowed.
//! - A double hold of one file (the engine never does this) replaces the old
//!   handle with the new one — one live handle per identity, the newest wins.
//! - Times are applied with whole-second precision and the Windows-epoch
//!   convention of lib.rs's `local_time`; anything before the Windows epoch
//!   clamps to zero because `FILETIME` cannot represent it.

use std::ffi::c_void;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use super::WinFs;
use super::reads::{
    HandleGuard, identity_of_handle, io_error_from_win32, open_query_handle, to_wide,
};
use mdfile_core::ops::{CopyProgress, FileIdentity, Flow, Hold, Times};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CALL_NOT_IMPLEMENTED, ERROR_DIR_NOT_EMPTY,
    ERROR_FILE_EXISTS, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SAME_DEVICE,
    ERROR_NOT_SUPPORTED, ERROR_REQUEST_ABORTED, FILETIME, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_CALLBACK_STREAM_FINISHED,
    COPYFILE2_CALLBACK_STREAM_STARTED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2,
    CreateDirectoryW, CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileDispositionInfo, FileDispositionInfoEx,
    FileRenameInfo, FlushFileBuffers, OPEN_EXISTING, RemoveDirectoryW, SetFileInformationByHandle,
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
fn io_error_from_win32_write(code: u32) -> io::Error {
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

/// One entry's identity by path: a brief query-only open (reads.rs's
/// `open_query_handle`, which never traverses a reparse point and never
/// hydrates a placeholder), then `identity_of_handle` on it, closing on every
/// path. Errors where the volume cannot answer — `create_dir` and the
/// case-only rename carve-out need a definite identity, so an unanswerable
/// query is an honest error there.
fn identity_at(path: &Path) -> io::Result<FileIdentity> {
    let guard = HandleGuard(open_query_handle(path)?);
    identity_of_handle(guard.0)
        .ok_or_else(|| io::Error::other("the volume cannot answer identity queries for this path"))
}

/// One Unix whole second as a `FILETIME`: `(unix + epoch gap) * 10^7` ticks,
/// i128 math, clamped into the unsigned `FILETIME` range (a time before the
/// Windows epoch is not representable and clamps to zero). The documented
/// inverse of `reads.rs`'s `filetime_to_unix_seconds`.
fn unix_seconds_to_filetime(secs: i64) -> FILETIME {
    let ticks = (i128::from(secs) + UNIX_EPOCH_PRECEDES_WINDOWS_EPOCH_SECS) * TICKS_PER_SECOND;
    let clamped = ticks.clamp(0, i128::from(u64::MAX)) as u64;
    FILETIME {
        dwLowDateTime: clamped as u32,
        dwHighDateTime: (clamped >> 32) as u32,
    }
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
            let destination = unsafe { message.Info.StreamStarted.hDestinationFile };
            if !destination.is_null()
                && let Some(identity) = identity_of_handle(destination)
            {
                context.progress.destination_identity(identity);
            }
        }
        // This SDK header has no COPYFILE2_CALLBACK_STREAM_PROGRESS message;
        // the copied/total figures ride the chunk-finished and stream-finished
        // messages. They are forwarded verbatim — plain integer reads only.
        COPYFILE2_CALLBACK_CHUNK_FINISHED => {
            let info = unsafe { &message.Info.ChunkFinished };
            context
                .progress
                .progress(info.uliStreamBytesTransferred, info.uliTotalFileSize);
        }
        COPYFILE2_CALLBACK_STREAM_FINISHED => {
            let info = unsafe { &message.Info.StreamFinished };
            context
                .progress
                .progress(info.uliStreamBytesTransferred, info.uliTotalFileSize);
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

/// Write a `FILE_RENAME_INFO` onto `handle`, targeting `to`. The info struct
/// carries one `FileName` slot inline and the name continues it in memory, so
/// the buffer is laid out by field offsets (`offset_of!`, exact because every
/// field is at least 2-byte aligned). Returns the raw Win32 code on failure.
fn set_rename_info(handle: HANDLE, to: &Path, replace_if_exists: bool) -> Result<(), u32> {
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
    pub(super) fn create_dir_impl(&mut self, path: &Path) -> io::Result<FileIdentity> {
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call; no security
        // attributes. Any existing entry — file or directory — fails with
        // ERROR_ALREADY_EXISTS, so nothing is ever replaced.
        if unsafe { CreateDirectoryW(name.as_ptr(), core::ptr::null()) } == 0 {
            return Err(io_error_from_last_error_write());
        }
        identity_at(path)
    }

    /// `Fs::copy_file`'s body (mod.rs's trait impl delegates here).
    pub(super) fn copy_file_impl(
        &mut self,
        source: &Path,
        destination: &Path,
        progress: &mut dyn CopyProgress,
    ) -> io::Result<()> {
        let source_name = to_wide(source);
        let destination_name = to_wide(destination);
        let mut context = CopyContext {
            progress,
            cancel_requested: false,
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
        if context.cancel_requested {
            // CopyFile2 deleted the partial destination itself before
            // returning; report an interruption so the engine's cancelled
            // path recognises the shape.
            return Err(io::Error::new(io::ErrorKind::Interrupted, "copy cancelled"));
        }
        if result < 0 {
            return Err(io_error_from_hresult(result));
        }
        Ok(())
    }

    /// `Fs::rename_noreplace`'s body (mod.rs's trait impl delegates here).
    pub(super) fn rename_noreplace_impl(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let from_name = to_wide(from);
        // SAFETY: null-terminated UTF-16 buffer outliving the call; DELETE
        // access is what a rename needs, and FILE_FLAG_BACKUP_SEMANTICS makes
        // the same open work for directories.
        let handle = unsafe {
            CreateFileW(
                from_name.as_ptr(),
                DELETE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io_error_from_last_error_write());
        }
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
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call. Sharing
        // read+write lets concurrent readers and writers through; deletion is
        // not shared, so a concurrent removal cannot race the flush.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            // A readonly file (or an exclusively opened one) cannot be
            // flushed; that is a real failure the engine reports, honestly.
            return Err(io_error_from_last_error_write());
        }
        let guard = HandleGuard(handle);
        // SAFETY: a valid file handle opened above.
        if unsafe { FlushFileBuffers(guard.0) } == 0 {
            return Err(io_error_from_last_error_write());
        }
        Ok(())
    }

    /// `Fs::hold`'s body (mod.rs's trait impl delegates here). Open the file
    /// sharing READ ONLY: while the hold stands, no other handle can be
    /// opened for writing, truncation or deletion — readers keep reading. The
    /// handle lives in `self.holds`, keyed by identity, until `remove_via`,
    /// `release_hold` or Drop.
    ///
    /// Double hold: the engine never double-holds one file; if it happens,
    /// the new handle replaces the old (which is closed) and the `Hold` is
    /// returned — one live handle per identity, the newest wins, no leak.
    pub(super) fn hold_impl(&mut self, path: &Path) -> io::Result<Hold> {
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call.
        // GENERIC_READ | DELETE with FILE_SHARE_READ only is the hold's whole
        // point: no writer and no deleter while it stands.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | DELETE,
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
        let identity = identity_of_handle(guard.0).ok_or_else(|| {
            io::Error::other("the volume cannot answer identity queries for the file to hold")
        })?;
        // The handle's ownership moves into the map; the guard must not close
        // it on the way out.
        if let Some(held) = self.holds.get_mut(&identity) {
            // SAFETY: the previously held handle came from CreateFileW and was
            // only closed here.
            unsafe { CloseHandle(held.handle) };
            held.handle = guard.0;
        } else {
            self.holds
                .insert(identity, super::HeldFile { handle: guard.0 });
        }
        core::mem::forget(guard);
        Ok(Hold { identity })
    }

    /// `Fs::remove_via`'s body (mod.rs's trait impl delegates here).
    pub(super) fn remove_via_impl(&mut self, hold: &Hold) -> io::Result<()> {
        // By identity, never by name: a different file that took the name in
        // the meantime cannot be deleted instead.
        let handle = match self.holds.get(&hold.identity) {
            Some(held) => held.handle, // HANDLE is Copy; the borrow ends here
            None => {
                // The hold is gone: already consumed by remove_via, released,
                // or lost to a crash. The fake errors the same way.
                return Err(io::Error::new(io::ErrorKind::NotFound, "the hold is gone"));
            }
        };

        // Preferred: POSIX-semantics deletion — the NAME is removed
        // immediately while this handle stays open, so the removal is keyed to
        // this exact file, not to whatever occupies the name afterwards.
        let posix = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        };
        // SAFETY: `handle` is the held file's own handle and the info struct a
        // plain stack value of exactly the class's size.
        if unsafe {
            SetFileInformationByHandle(
                handle,
                FileDispositionInfoEx,
                core::ptr::addr_of!(posix).cast::<c_void>(),
                core::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            )
        } != 0
        {
            self.close_and_drop_hold(hold.identity);
            return Ok(());
        }
        let error = io_error_from_last_error_write();
        // Fallback for systems that refuse POSIX semantics (the class needs
        // Windows 10 1709+): plain delete-on-close. The delete lands when the
        // handle closes — and remove_via performs that close immediately
        // below, so the name is gone when this call returns. The fallback is
        // explicit so its deferred-until-close shape stays visible.
        let code = match error.raw_os_error() {
            Some(code) => code as u32,
            None => 0, // not a Win32 code: never the fallback's shape
        };
        if matches!(
            code,
            ERROR_INVALID_PARAMETER
                | ERROR_INVALID_FUNCTION
                | ERROR_CALL_NOT_IMPLEMENTED
                | ERROR_NOT_SUPPORTED
        ) {
            let plain = FILE_DISPOSITION_INFO { DeleteFile: 1u8 };
            // SAFETY: as above — the held handle and a stack struct of the
            // exact class size.
            if unsafe {
                SetFileInformationByHandle(
                    handle,
                    FileDispositionInfo,
                    core::ptr::addr_of!(plain).cast::<c_void>(),
                    core::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            } == 0
            {
                // The hold stays: the file keeps its name and its guard.
                return Err(io_error_from_last_error_write());
            }
            self.close_and_drop_hold(hold.identity);
            return Ok(());
        }
        // Any other failure (a reader elsewhere without share-delete, a
        // readonly attribute, and so on): the hold stays.
        Err(error)
    }

    /// `Fs::release_hold`'s body (mod.rs's trait impl delegates here).
    pub(super) fn release_hold_impl(&mut self, hold: Hold) {
        // Idempotent by contract: a hold consumed by remove_via, lost to a
        // crash, or released twice is a no-op, not an error.
        self.close_and_drop_hold(hold.identity);
    }

    /// `Fs::remove_dir_if_empty`'s body (mod.rs's trait impl delegates here).
    pub(super) fn remove_dir_if_empty_impl(&mut self, path: &Path) -> io::Result<()> {
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call. Windows
        // refuses a non-empty directory with ERROR_DIR_NOT_EMPTY and the
        // child survives; ERROR_FILE_NOT_FOUND covers an already-gone path.
        if unsafe { RemoveDirectoryW(name.as_ptr()) } == 0 {
            return Err(io_error_from_last_error_write());
        }
        Ok(())
    }

    /// `Fs::set_dir_times`'s body (mod.rs's trait impl delegates here).
    pub(super) fn set_dir_times_impl(&mut self, path: &Path, times: Times) -> io::Result<()> {
        let name = to_wide(path);
        // SAFETY: null-terminated UTF-16 buffer outliving the call.
        // FILE_WRITE_ATTRIBUTES carries no data access;
        // FILE_FLAG_BACKUP_SEMANTICS is what makes a directory openable.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_WRITE_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io_error_from_last_error_write());
        }
        let guard = HandleGuard(handle);
        let created = unix_seconds_to_filetime(times.created);
        let modified = unix_seconds_to_filetime(times.modified);
        // SAFETY: a valid directory handle; both FILETIMEs are plain stack
        // values; the access time stays untouched (null).
        if unsafe { SetFileTime(guard.0, &created, core::ptr::null(), &modified) } == 0 {
            return Err(io_error_from_last_error_write());
        }
        Ok(())
    }
}

impl WinFs {
    /// Close one held handle and remove it from the table — the shared tail
    /// of `remove_via` (success paths) and `release_hold` (always).
    fn close_and_drop_hold(&mut self, identity: FileIdentity) {
        if let Some(held) = self.holds.remove(&identity) {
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
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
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
        identity_at(path).expect("test identity query")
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
        assert_eq!(identity, identity_at_path(&dir));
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
        assert_eq!(hold.identity, identity_at_path(&file));
        // While the hold stands, a write-open fails with a sharing violation:
        // the hold's handle shares read only.
        let violation = try_open_for_write(&file).expect_err("blocked while held");
        assert_eq!(violation, ERROR_SHARING_VIOLATION);
        // Readers keep reading.
        assert_eq!(std::fs::read(&file).unwrap(), b"held content");
        fs.release_hold(hold);
        try_open_for_write(&file).expect("writable again after release");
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
            identity: FileIdentity {
                volume: VolumeId(0x1234_5678),
                file: 0xDEAD_BEEF_CAFE_F00D_0000_0000_0000_0001,
            },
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
    fn set_dir_times_applies_unix_seconds() {
        let fixture = Fixture::new("dir_times");
        let dir = fixture.path().join("when");
        std::fs::create_dir(&dir).unwrap();
        let times = Times {
            created: 1_700_000_000,
            modified: 1_700_012_345,
        };
        let mut fs = WinFs::new();
        fs.set_dir_times(&dir, times).expect("apply times");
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
