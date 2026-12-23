//! The operation journal's own storage behind the same [`Fs`] trait, so a
//! fault can hit the journal and the disk alike (PLAN §5.4).
//!
//! The journal file is created exclusively (`CREATE_NEW`) with write access;
//! appends reach the file's cached content immediately and durability comes
//! only from [`Fs::journal_flush`], whose result is checked (the §5.4 pin).
//! `FILE_FLAG_DELETE_ON_CLOSE` is deliberately NOT set: a journal must
//! outlive its handle so a fresh process can recover from it.
//!
//! # Honest deviation: share mode
//!
//! The exclusive open shares read (`FILE_SHARE_READ`) rather than sharing
//! nothing. A write-only handle that shares nothing cannot be read at all —
//! by anyone, including this process — but [`Fs::journal_read`] must show a
//! same-process read its appended, not-yet-flushed lines (the trait's
//! contract: "only a crash loses those"). Writers stay excluded: a second
//! writer, exclusive or not, still fails (mapped to `AlreadyExists`), so
//! exclusive *ownership* against mutation holds exactly as the trait
//! requires; concurrent readers are harmless to an append-only log.
//!
//! Recovery and undo take the same kind of handle on a journal they did not write
//! ([`Fs::journal_claim`]) and keep it until this `WinFs` is dropped, so a journal is
//! deleted or archived only after that. A claimed journal can be appended to: it gets one
//! more line, saying who took over.
//!
//! Like the fake, journal line bytes are prepared and checksummed by the
//! caller; this module stores them verbatim. Names are UTF-16 and converted
//! lossily on the read path — the engine requires UTF-8-representable names,
//! the recorded honest gap.
//!
//! Tests run on the local machine's temp NTFS volume only (`std::env::
//! temp_dir`, per-test directories with the pid in the name, removed at the
//! end with failures tolerated). Nothing outside a fixture is touched.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use mdfile_core::ops::JournalLine;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_END, FILE_SHARE_READ, FILE_SHARE_WRITE, FlushFileBuffers,
    OPEN_EXISTING, ReadFile, SetFilePointerEx, WriteFile,
};

use super::WinFs;
use super::reads::{HandleGuard, io_error_from_last_error, io_error_from_win32, to_wide};

/// A fixed 64 KiB read buffer for journal reads; read buffers stay
/// fixed-size, never growing with the journal's length.
const READ_BUFFER: usize = 64 * 1024;

// The journal's bodies, as inherent `*_impl` methods on `WinFs`: a trait
// cannot legally be split across several `impl Fs for WinFs` blocks, so
// mod.rs hosts the one pure-delegation trait impl and each module owns its
// bodies (the fake's own pattern).
impl WinFs {
    pub(super) fn journal_open_impl(&mut self, path: &Path) -> io::Result<()> {
        // The exclusive-ownership contract, in-process: a second open of a
        // journal this WinFs already owns errors before any system call.
        if self.journals.contains_key(path) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "journal already owned by this process",
            ));
        }
        let wide = to_wide(path);
        // CREATE_NEW fails when any entry holds the name; no
        // FILE_FLAG_DELETE_ON_CLOSE — journals outlive the handle for
        // recovery. FILE_SHARE_READ admits journal_read's second handle
        // (the module doc's recorded deviation); writers stay excluded.
        // SAFETY: `wide` is NUL-terminated UTF-16; the rest are plain values.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ,
                std::ptr::null(),
                CREATE_NEW,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            // SAFETY: immediately after the failed CreateFileW above.
            let code = unsafe { GetLastError() };
            // A second owner surfaces as "exists" (the file was left by an
            // earlier, now-closed run) or as a sharing violation (the owner's
            // handle is alive). Both mean: already owned.
            return Err(match code {
                ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS | ERROR_SHARING_VIOLATION => {
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("journal already exists or is exclusively owned (os error {code})"),
                    )
                }
                _ => io_error_from_win32(code),
            });
        }
        self.journals
            .insert(path.to_path_buf(), super::JournalFile { handle });
        Ok(())
    }

    /// Own a journal an earlier run left. The handle that says so shares reading only,
    /// like the one the run itself kept, so whichever process is second is refused:
    /// a second recovery, or a recovery of a job that is still running.
    pub(super) fn journal_claim_impl(&mut self, path: &Path) -> io::Result<()> {
        if self.journals.contains_key(path) || self.claimed.contains_key(path) {
            return Ok(());
        }
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated UTF-16; the rest are plain values.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            // SAFETY: immediately after the failed CreateFileW above.
            let code = unsafe { GetLastError() };
            return Err(match code {
                ERROR_SHARING_VIOLATION => io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "another process owns the journal",
                ),
                _ => io_error_from_win32(code),
            });
        }
        let guard = HandleGuard(handle);
        // What is appended goes behind what the earlier run wrote.
        // SAFETY: a live file handle; the new position is not asked for.
        if unsafe { SetFilePointerEx(handle, 0, std::ptr::null_mut(), FILE_END) } == 0 {
            return Err(io_error_from_last_error());
        }
        std::mem::forget(guard);
        self.claimed
            .insert(path.to_path_buf(), super::JournalFile { handle });
        Ok(())
    }

    pub(super) fn journal_append_impl(&mut self, path: &Path, line: &[u8]) -> io::Result<()> {
        append_to(journal_handle(self, path)?, line)
    }

    pub(super) fn journal_flush_impl(&mut self, path: &Path) -> io::Result<()> {
        flush_journal(journal_handle(self, path)?)
    }

    pub(super) fn journal_read_impl(&mut self, path: &Path) -> io::Result<Vec<Vec<u8>>> {
        // Read through a second, read-only handle whether or not this process
        // still owns the journal: a fresh process has no entry in the map,
        // and the same process's exclusive open admits this reader via
        // FILE_SHARE_READ (the module doc's recorded deviation). The open
        // does not share DELETE: a reader never consents to a concurrent
        // removal of the journal it is recovering.
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated UTF-16; the rest are plain values.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io_error_from_last_error());
        }
        let _guard = HandleGuard(handle);
        let mut all = Vec::new();
        let mut buf = [0u8; READ_BUFFER];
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
            all.extend_from_slice(&buf[..read as usize]);
        }
        Ok(split_lines(&all))
    }
}

/// Write the line a copy asked for on its way ([`CopyProgress::journal_line`]). The copy's
/// callback cannot reach the whole [`WinFs`], only the journals this process writes.
///
/// [`CopyProgress::journal_line`]: mdfile_core::ops::CopyProgress::journal_line
pub(super) fn write_from_copy(
    journals: &BTreeMap<PathBuf, super::JournalFile>,
    line: &JournalLine,
) -> io::Result<()> {
    let handle = journals
        .get(&line.path)
        .ok_or_else(|| io::Error::other("journal not open"))?
        .handle;
    append_to(handle, &line.bytes)?;
    if line.flush {
        flush_journal(handle)?;
    }
    Ok(())
}

/// Append one line at the end of an open journal.
fn append_to(handle: HANDLE, line: &[u8]) -> io::Result<()> {
    let length = u32::try_from(line.len())
        .map_err(|_| io::Error::other("journal line longer than u32::MAX"))?;
    let mut written: u32 = 0;
    // SAFETY: a synchronous (non-overlapped) handle; the buffer is passed
    // with its own length; the out-count is a valid u32.
    if unsafe {
        WriteFile(
            handle,
            line.as_ptr(),
            length,
            &mut written,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io_error_from_last_error());
    }
    if written != length {
        // The engine treats a partial journal write as a stop-everything
        // fault; never report success for bytes that did not land.
        return Err(io::Error::other("short journal write"));
    }
    Ok(())
}

fn flush_journal(handle: HANDLE) -> io::Result<()> {
    // The checked flush is a §5.4 pin: the result is never ignored, and a
    // failed flush stops destructive work at the engine's level.
    // SAFETY: the handle is an open, writable file handle.
    if unsafe { FlushFileBuffers(handle) } == 0 {
        return Err(io_error_from_last_error());
    }
    Ok(())
}

/// The stored exclusive handle for a journal this process opened or claimed; `journal not
/// open` otherwise (the fake's wording for the same situation).
fn journal_handle(fs: &WinFs, path: &Path) -> io::Result<HANDLE> {
    fs.journals
        .get(path)
        .or_else(|| fs.claimed.get(path))
        .map(|journal| journal.handle)
        .ok_or_else(|| io::Error::other("journal not open"))
}

/// Split raw journal bytes on `\n` boundaries, keeping each line's trailing
/// `\n`. The last line is included as-is: a torn tail (a crash mid-append)
/// is just a partial last line, which the engine's checksum parser drops.
fn split_lines(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(bytes[start..=index].to_vec());
            start = index + 1;
        }
    }
    if start < bytes.len() {
        lines.push(bytes[start..].to_vec());
    }
    lines
}

// ---- tests ----

// These tests run on the local machine's temp NTFS volume only. Every fixture
// is a fresh `std::env::temp_dir()` directory with the pid and test name in
// it, created here and removed at the end (cleanup failures tolerated).
// Nothing outside a fixture is touched; no network drives, no removable media.

#[cfg(test)]
mod tests {
    use super::*;
    use mdfile_core::ops::Fs; // the tests drive WinFs through the trait surface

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

    #[test]
    fn second_open_of_the_same_path_errors_already_exists() {
        let dir = fixture("journal_second_open");
        let journal = dir.join("job.journal");
        let mut fs = WinFs::new();
        fs.journal_open(&journal).expect("first open");
        let err = fs.journal_open(&journal).expect_err("second open");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        cleanup(&dir);
    }

    #[test]
    fn append_flush_read_round_trips_lines_with_trailing_newlines() {
        let dir = fixture("journal_round_trip");
        let journal = dir.join("job.journal");
        let mut fs = WinFs::new();
        fs.journal_open(&journal).expect("open");
        fs.journal_append(&journal, b"line one\n").expect("append");
        fs.journal_append(&journal, b"line two\n").expect("append");
        fs.journal_append(&journal, b"line three\n")
            .expect("append");
        fs.journal_flush(&journal).expect("flush");
        let lines = fs.journal_read(&journal).expect("read");
        assert_eq!(
            lines,
            vec![
                b"line one\n".to_vec(),
                b"line two\n".to_vec(),
                b"line three\n".to_vec()
            ],
            "each line keeps its trailing newline, as the fake does"
        );
        cleanup(&dir);
    }

    /// Who took a journal over is added to it by the one that did.
    #[test]
    fn a_claimed_journal_takes_lines_at_its_end() {
        let dir = fixture("journal_claimed");
        let journal = dir.join("job.journal");
        let mut run = WinFs::new();
        run.journal_open(&journal).expect("open");
        run.journal_append(&journal, b"the run\n").expect("append");
        drop(run);
        let mut recovery = WinFs::new();
        recovery
            .journal_append(&journal, b"too early\n")
            .expect_err("only what is claimed is written to");
        recovery.journal_claim(&journal).expect("claim");
        recovery
            .journal_append(&journal, b"the recovery\n")
            .expect("append");
        recovery.journal_flush(&journal).expect("flush");
        assert_eq!(
            std::fs::read_to_string(&journal).expect("read"),
            "the run\nthe recovery\n"
        );
        drop(recovery);
        cleanup(&dir);
    }

    #[test]
    fn unflushed_lines_are_visible_to_the_same_process_read() {
        let dir = fixture("journal_unflushed");
        let journal = dir.join("job.journal");
        let mut fs = WinFs::new();
        fs.journal_open(&journal).expect("open");
        fs.journal_append(&journal, b"pending\n").expect("append");
        // No flush: the trait's contract says a same-process read still sees
        // the appended lines — only a crash loses those.
        let lines = fs.journal_read(&journal).expect("read");
        assert_eq!(lines, vec![b"pending\n".to_vec()]);
        cleanup(&dir);
    }

    #[test]
    fn torn_tail_is_returned_as_a_partial_last_line() {
        let dir = fixture("journal_torn");
        let journal = dir.join("job.journal");
        let mut fs = WinFs::new();
        fs.journal_open(&journal).expect("open");
        fs.journal_append(&journal, b"alpha\n").expect("append");
        fs.journal_append(&journal, b"beta\n").expect("append");
        fs.journal_flush(&journal).expect("flush");
        drop(fs); // the crash: the exclusive handle dies with the process

        // The torn tail: raw bytes with no trailing newline, written by a
        // separate (std) handle, exactly as a crash mid-append leaves them.
        use std::io::Write;
        let mut raw = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .expect("reopen for the torn tail");
        raw.write_all(b"tor").expect("write partial line");
        drop(raw);

        // A fresh process (a new WinFs) reads the durable lines plus the tail.
        let mut recovery = WinFs::new();
        let lines = recovery.journal_read(&journal).expect("recovery read");
        assert_eq!(
            lines,
            vec![b"alpha\n".to_vec(), b"beta\n".to_vec(), b"tor".to_vec()],
            "the torn tail is the partial last line, as-is"
        );
        cleanup(&dir);
    }

    #[test]
    fn read_of_a_never_opened_path_is_not_found() {
        let dir = fixture("journal_missing");
        let mut fs = WinFs::new();
        let err = fs
            .journal_read(&dir.join("absent.journal"))
            .expect_err("read of a missing journal");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        cleanup(&dir);
    }

    #[test]
    fn append_and_flush_without_an_open_journal_error() {
        let dir = fixture("journal_not_open");
        let journal = dir.join("job.journal");
        let mut fs = WinFs::new();
        let err = fs
            .journal_append(&journal, b"line\n")
            .expect_err("append without open");
        assert!(err.to_string().contains("journal not open"));
        let err = fs.journal_flush(&journal).expect_err("flush without open");
        assert!(err.to_string().contains("journal not open"));
        cleanup(&dir);
    }

    #[test]
    fn dropping_winfs_keeps_the_journal_file_and_refuses_a_new_owner() {
        let dir = fixture("journal_drop");
        let journal = dir.join("job.journal");
        {
            let mut fs = WinFs::new();
            fs.journal_open(&journal).expect("open");
            fs.journal_append(&journal, b"kept\n").expect("append");
            fs.journal_flush(&journal).expect("flush");
            // No explicit close: Drop must not panic and must not delete.
        }
        // The journal outlives the handle (no FILE_FLAG_DELETE_ON_CLOSE).
        let raw = std::fs::read(&journal).expect("journal file survived the drop");
        assert_eq!(raw, b"kept\n");
        // A later exclusive run cannot re-create it: the name is taken.
        let mut fresh = WinFs::new();
        let err = fresh.journal_open(&journal).expect_err("second run's open");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        cleanup(&dir);
    }

    /// Two mdfile processes: while one runs or recovers a job, the other cannot take it.
    #[test]
    fn a_journal_has_one_owner_at_a_time() {
        let dir = fixture("journal_claim");
        let journal = dir.join("job.journal");
        let mut running = WinFs::new();
        running.journal_open(&journal).expect("open");
        running.journal_append(&journal, b"line\n").expect("append");
        let mut other = WinFs::new();
        let busy = other.journal_claim(&journal).expect_err("the job runs");
        assert_eq!(busy.kind(), io::ErrorKind::ResourceBusy);
        running.journal_claim(&journal).expect("its own journal");
        drop(running);

        other.journal_claim(&journal).expect("the run is over");
        other.journal_claim(&journal).expect("already its own");
        assert_eq!(other.journal_read(&journal).expect("read").len(), 1);
        let mut third = WinFs::new();
        let busy = third.journal_claim(&journal).expect_err("being recovered");
        assert_eq!(busy.kind(), io::ErrorKind::ResourceBusy);
        drop(other);
        third.journal_claim(&journal).expect("free again");
        let missing = third
            .journal_claim(&dir.join("absent.journal"))
            .expect_err("no such journal");
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        drop(third);
        cleanup(&dir);
    }

    #[test]
    fn split_lines_keeps_newlines_and_the_torn_tail() {
        assert_eq!(
            split_lines(b"a\nbb\nccc\n"),
            vec![b"a\n".to_vec(), b"bb\n".to_vec(), b"ccc\n".to_vec()]
        );
        assert_eq!(
            split_lines(b"a\nbb\ntorn"),
            vec![b"a\n".to_vec(), b"bb\n".to_vec(), b"torn".to_vec()]
        );
        assert_eq!(split_lines(b"only"), vec![b"only".to_vec()]);
        assert!(split_lines(b"").is_empty());
        assert_eq!(split_lines(b"one\n"), vec![b"one\n".to_vec()]);
    }
}
