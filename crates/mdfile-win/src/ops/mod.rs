//! The real Windows adapter over [`Fs`](mdfile_core::ops::Fs) — M3 task 3
//! (PLAN §9). One implementation each of the same trait: this one against the
//! real disk (`CopyFile2`, `CreateFileW` holds, `FlushFileBuffers`, BCrypt
//! SHA-256, §5.6), [`FakeFs`](mdfile_core::ops::FakeFs) against memory.
//!
//! # Layout
//!
//! - [`reads`]: `stat`, `read_dir`, `volume`, `final_path`, `fingerprint` — the read surface
//!   planning, rechecks and verification use.
//! - [`writes`]: `create_dir`, `copy_file` (`CopyFile2` with its callback),
//!   `rename_noreplace`, `rename_durably`, `flush`, `hold`/`remove_via`/`release_hold`,
//!   `remove_dir_if_empty`, `set_dir_info`.
//! - [`journal`]: the journal file's own storage behind the same trait, so a
//!   fault can hit the journal and the disk alike.
//! - `bin`: the Recycle Bin ([`Bin`](mdfile_core::ops::Bin)), through the helper
//!   process of [`crate::shell_host`].
//! - [`fault`]: the call-counting wrapper (`fail_at`) that runs the fake's
//!   invariant sweeps against this adapter.
//!
//! The `Fs` impl's bodies are split across those files. A trait cannot
//! legally be split across several `impl Fs for WinFs` blocks (coherence
//! rejects the second one outright), so each module owns its calls as
//! inherent `*_impl` methods on [`WinFs`] — the fake's own pattern — and the
//! single trait impl at the bottom of this file is pure delegation, one line
//! per call. The partition is exactly the module list above.
//!
//! # Honest gaps (task 3's scope)
//!
//! - Fingerprints are BCrypt SHA-256 over the primary stream and every named
//!   stream, per §5.6 — deliberately a DIFFERENT format from the fake's test
//!   FNV digest. Fingerprints are only ever compared against ones the same
//!   implementation produced (the engine's invariant), never across the two.
//! - Cloud placeholders are never opened for reading: `fingerprint` of a
//!   placeholder errors rather than triggering a download (PLAN §5.4).
//! - `fault::FaultFs` injects failures and (on the fake) process-crash
//!   semantics; real process kills against a real volume are task 9's
//!   real-filesystem acceptance, not this task.
//! - Tested on the local NTFS system drive's temp space, and on a second and a FAT
//!   volume where `MDFILE_TEST_SECOND_VOLUME` and `MDFILE_TEST_FAT_VOLUME` name one
//!   (a mounted VHD will do). SMB and real USB sticks belong to task 9.

// Submodule declarations for the partition above. (Added by task 3's reads/
// journal builder so the mandated `mdfile_win::ops::reads`/`...::journal`
// test filters resolve; the stubs of the other two builders compile as-is.)
mod bin;
#[cfg(test)]
mod bin_tests;
pub mod fault;
pub mod journal;
pub mod reads;
#[cfg(test)]
mod real_disk;
#[cfg(test)]
mod spare_volume;
#[cfg(test)]
mod testing;
pub mod writes;

use windows_sys::Win32::Foundation::HANDLE;

use std::collections::BTreeMap;
use std::path::PathBuf;

/// One open hold: a handle with DELETE and read access, sharing read only, so
/// nothing else can modify or delete the file while it stands (PLAN §5.4).
/// Deletion goes through this handle by identity, never by name.
pub(super) struct HeldFile {
    pub handle: HANDLE,
}

/// One journal file's exclusive handle, kept for the trait's append and
/// flush calls (`FILE_SHARE_NONE`, so a second exclusive open fails).
pub(super) struct JournalFile {
    pub handle: HANDLE,
}

/// The real-disk [`Fs`](mdfile_core::ops::Fs) implementation. Holds and
/// journals keep their handles here, keyed by the hold's own number and by path, so
/// `remove_via` deletes what the handle holds and a dropped [`WinFs`] never leaks an
/// open handle.
pub struct WinFs {
    pub(super) holds: BTreeMap<u64, HeldFile>,
    pub(super) next_hold: u64,
    pub(super) journals: BTreeMap<PathBuf, JournalFile>,
    /// Journals of earlier runs, owned while they are recovered or undone.
    pub(super) claimed: BTreeMap<PathBuf, JournalFile>,
    /// Who recycles; `None` until something is to be.
    pub(super) recycler: Option<bin::Recycler>,
    /// What the bins' records said when they were last read, by the bin's folder.
    pub(super) bin_sizes: BTreeMap<PathBuf, bin::RecordSizes>,
}

impl WinFs {
    pub fn new() -> Self {
        WinFs {
            holds: BTreeMap::new(),
            next_hold: 1,
            journals: BTreeMap::new(),
            claimed: BTreeMap::new(),
            recycler: None,
            bin_sizes: BTreeMap::new(),
        }
    }

    /// Use this helper process for the Recycle Bin, not one of this very program.
    #[doc(hidden)]
    pub fn with_shell_host(host: crate::shell_host::ShellHost) -> Self {
        let mut fs = WinFs::new();
        fs.recycler = Some(bin::Recycler::Host(host));
        fs
    }

    /// The helper's process, if there is one now.
    #[doc(hidden)]
    pub fn shell_host_process(&self) -> Option<u32> {
        match &self.recycler {
            Some(bin::Recycler::Host(host)) => host.process(),
            _ => None,
        }
    }
}

impl Default for WinFs {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WinFs {
    fn drop(&mut self) {
        // A failed, cancelled or finished job must not leave a file held
        // (the Fs contract for release_hold); Drop is the last line of
        // defence for both handle tables.
        for (_, held) in std::mem::take(&mut self.holds) {
            // SAFETY: the handle came from CreateFileW and was not closed
            // anywhere else; closing once here is the only close.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(held.handle) };
        }
        let journals = std::mem::take(&mut self.journals);
        for (_, journal) in journals
            .into_iter()
            .chain(std::mem::take(&mut self.claimed))
        {
            // SAFETY: as above — the exclusive journal handle's only close.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(journal.handle) };
        }
    }
}

// The one `impl Fs for WinFs`: pure delegation to the inherent `*_impl`
// bodies each module owns. `reads` owns the read surface, `writes` the
// mutations, `journal` the journal storage. (Delegation calls into
// `writes.rs`'s bodies resolve once task 3's write-surface builder lands
// them; nothing else in this impl carries logic.)
impl mdfile_core::ops::Fs for WinFs {
    fn bin(&mut self) -> Option<&mut dyn mdfile_core::ops::Bin> {
        Some(self)
    }

    // ---- reads (reads.rs) ----
    fn stat(&mut self, path: &std::path::Path) -> std::io::Result<mdfile_core::ops::FileInfo> {
        self.stat_impl(path)
    }
    fn read_dir(
        &mut self,
        path: &std::path::Path,
    ) -> std::io::Result<Vec<mdfile_core::ops::DirEntry>> {
        self.read_dir_impl(path)
    }
    fn volume(&mut self, path: &std::path::Path) -> std::io::Result<mdfile_core::ops::VolumeInfo> {
        self.volume_impl(path)
    }
    fn final_path(&mut self, path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        self.final_path_impl(path)
    }
    fn fingerprint(
        &mut self,
        path: &std::path::Path,
    ) -> std::io::Result<mdfile_core::ops::ContentFingerprint> {
        self.fingerprint_impl(path)
    }

    // ---- mutations (writes.rs) ----
    fn adds_nothing(
        &mut self,
        partial: &std::path::Path,
        source: &std::path::Path,
    ) -> std::io::Result<bool> {
        self.adds_nothing_impl(partial, source)
    }
    fn create_dir(
        &mut self,
        path: &std::path::Path,
    ) -> std::io::Result<Option<mdfile_core::ops::FileIdentity>> {
        self.create_dir_impl(path)
    }
    fn copy_file(
        &mut self,
        source: &std::path::Path,
        destination: &std::path::Path,
        progress: &mut dyn mdfile_core::ops::CopyProgress,
    ) -> std::io::Result<()> {
        self.copy_file_impl(source, destination, progress)
    }
    fn rename_noreplace(
        &mut self,
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        self.rename_noreplace_impl(from, to)
    }
    fn rename_durably(
        &mut self,
        from: &std::path::Path,
        to: &std::path::Path,
        patience: mdfile_core::ops::Patience,
    ) -> std::io::Result<()> {
        self.rename_durably_impl(from, to, patience)
    }
    fn flush(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.flush_impl(path)
    }
    fn hold(&mut self, path: &std::path::Path) -> std::io::Result<mdfile_core::ops::Hold> {
        self.hold_impl(path)
    }
    fn hold_to_read(&mut self, path: &std::path::Path) -> std::io::Result<mdfile_core::ops::Hold> {
        self.hold_to_read_impl(path)
    }
    fn remove_via(&mut self, hold: &mdfile_core::ops::Hold) -> std::io::Result<()> {
        self.remove_via_impl(hold)
    }
    fn release_hold(&mut self, hold: mdfile_core::ops::Hold) {
        self.release_hold_impl(hold)
    }
    fn remove_dir_if_empty(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.remove_dir_if_empty_impl(path)
    }
    fn set_dir_info(
        &mut self,
        path: &std::path::Path,
        times: mdfile_core::ops::Times,
        attrs: mdfile_core::ops::Attrs,
    ) -> std::io::Result<()> {
        self.set_dir_info_impl(path, times, attrs)
    }

    // ---- journal storage (journal.rs) ----
    fn journal_open(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.journal_open_impl(path)
    }
    fn journal_claim(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.journal_claim_impl(path)
    }
    fn journal_append(&mut self, path: &std::path::Path, line: &[u8]) -> std::io::Result<()> {
        self.journal_append_impl(path, line)
    }
    fn journal_flush(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.journal_flush_impl(path)
    }
    fn journal_read(&mut self, path: &std::path::Path) -> std::io::Result<Vec<Vec<u8>>> {
        self.journal_read_impl(path)
    }
}
