//! The disk calls of the operation engine, every one behind a trait (PLAN §5.4).
//!
//! The real Windows adapter (later M3 work, in the toolkit per §6 item 11) maps these
//! calls onto `CopyFile2`, `CreateFileW` holds and `FlushFileBuffers`. The fake
//! implementation ([`super::fake::FakeFs`]) is the other implementation and can fail at
//! any step, which is what the invariant suite runs against.

use std::io;
use std::path::{Path, PathBuf};

/// A volume, identified the way Windows identifies one: a serial number, not a letter.
///
/// A mapped drive, `subst`, a junction or a UNC path that reach the same volume
/// produce the same id, which is what makes self-copy detection work across aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VolumeId(pub u64);

/// A file's identity: the volume plus the volume's own file id (128-bit on NTFS).
///
/// Identities may be reused by a filesystem after deletion; the engine never treats
/// an identity alone as proof that a file is "the same one" across a deletion.
/// Where the volume cannot answer (some network paths), the identity is [`None`]
/// and the planner refuses destructive steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    pub volume: VolumeId,
    pub file: u128,
}

/// What a volume can hold, as far as the engine's decisions need to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeCaps {
    /// NTFS-style named streams. FAT32 and exFAT cannot represent them.
    pub named_streams: bool,
    /// Sparse allocation is supported (`COPY_FILE_ENABLE_SPARSE_COPY` targets).
    pub sparse: bool,
    /// EFS encryption is supported.
    pub encryption: bool,
    /// Directory name lookups are case-sensitive (per-directory sensitivity
    /// reported at volume granularity by the fake; the real adapter refines this).
    pub case_sensitive_dirs: bool,
    /// File identities can be compared across paths on this volume. Some network
    /// paths cannot answer; destructive steps are refused there.
    pub identity_comparable: bool,
    /// Removable media (USB sticks and similar).
    pub removable: bool,
    /// A network share.
    pub network: bool,
    /// The largest file the volume can hold, where it has a limit worth asking
    /// about (FAT32: one byte short of 4 GB).
    pub max_file_bytes: Option<u64>,
}

/// The volume capabilities the fake models for NTFS.
pub const NTFS: VolumeCaps = VolumeCaps {
    named_streams: true,
    sparse: true,
    encryption: true,
    case_sensitive_dirs: false,
    identity_comparable: true,
    removable: false,
    network: false,
    max_file_bytes: None,
};

/// The volume capabilities the fake models for FAT32. Windows gives files there no
/// identity, so nothing on such a volume can be told apart by one.
pub const FAT32: VolumeCaps = VolumeCaps {
    named_streams: false,
    sparse: false,
    encryption: false,
    case_sensitive_dirs: false,
    identity_comparable: false,
    removable: false,
    network: false,
    max_file_bytes: Some(u32::MAX as u64),
};

/// The volume capabilities the fake models for an SMB share.
pub const SMB_SHARE: VolumeCaps = VolumeCaps {
    named_streams: true,
    sparse: false,
    encryption: false,
    case_sensitive_dirs: false,
    identity_comparable: true,
    removable: false,
    network: true,
    max_file_bytes: None,
};

/// A share whose identity queries cannot be trusted: the planner refuses
/// destructive steps on it (PLAN §5.4, "Where identities cannot be compared").
pub const OPAQUE_SHARE: VolumeCaps = VolumeCaps {
    named_streams: true,
    sparse: false,
    encryption: false,
    case_sensitive_dirs: false,
    identity_comparable: false,
    removable: false,
    network: true,
    max_file_bytes: None,
};

/// Per-volume state the engine checks against its plan (free space is an estimate;
/// PLAN §5.4 "Bin policy and recovery" applies the same rule to occupancy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    pub id: VolumeId,
    pub free_bytes: u64,
    pub caps: VolumeCaps,
}

/// Attribute bits the engine plans against. Directory is kept apart from the
/// flags that a copy preserves, since a directory's kind is not an attribute
/// a destination volume can lose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs(u16);

impl Attrs {
    pub const DIRECTORY: Attrs = Attrs(1 << 0);
    pub const READONLY: Attrs = Attrs(1 << 1);
    pub const HIDDEN: Attrs = Attrs(1 << 2);
    pub const SYSTEM: Attrs = Attrs(1 << 3);
    pub const SPARSE: Attrs = Attrs(1 << 4);
    pub const ENCRYPTED: Attrs = Attrs(1 << 5);
    pub const COMPRESSED: Attrs = Attrs(1 << 6);
    /// A cloud placeholder (OneDrive and similar). Never downloaded by planning,
    /// checking or recovery (PLAN §5.4).
    pub const PLACEHOLDER: Attrs = Attrs(1 << 7);

    pub const fn contains(self, other: Attrs) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: Attrs) -> Attrs {
        Attrs(self.0 | other.0)
    }

    pub const fn without(self, other: Attrs) -> Attrs {
        Attrs(self.0 & !other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The attributes a folder keeps when it is copied, moved or restored. A
    /// folder's other bits describe its volume or its content, not its owner's
    /// choices.
    pub const KEPT_BY_FOLDERS: Attrs = Attrs(Self::READONLY.0 | Self::HIDDEN.0 | Self::SYSTEM.0);

    /// The part of `self` that `mask` names.
    pub const fn only(self, mask: Attrs) -> Attrs {
        Attrs(self.0 & mask.0)
    }

    /// The raw bits, for the journal.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Bits a journal recorded, limited to what a folder keeps.
    pub const fn folder_bits(bits: u64) -> Attrs {
        Attrs(bits as u16).only(Self::KEPT_BY_FOLDERS)
    }
}

/// The reparse point kind of an entry, classified before any decision to copy it
/// (review §7: "Classify reparse points before deciding how to copy them").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reparse {
    /// A symbolic link. Copied as a link where supported, otherwise reported.
    Symlink,
    /// A junction. Never traversed automatically.
    Junction,
    /// A cloud placeholder backed by a reparse point.
    Placeholder,
    /// Anything else. Skipped and listed.
    Other,
}

/// Times are whole seconds from a fixed epoch (the fake clock's units). Precision
/// beyond a second is not meaningful on FAT, and the engine only ever compares them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Times {
    pub created: i64,
    pub modified: i64,
}

/// One entry's metadata as the planner needs it, reused from enumeration where the
/// real filesystem provides it (review §11: avoid unnecessary metadata calls).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    /// `None` where the volume cannot answer.
    pub identity: Option<FileIdentity>,
    pub size: u64,
    /// Sum of named-stream bytes beyond the primary stream. Always 0 in a
    /// [`DirEntry`]: only [`Fs::stat`] knows.
    pub alt_stream_bytes: u64,
    /// Whether any named stream exists, or might (a volume that failed to
    /// answer). Always false in a [`DirEntry`]: only [`Fs::stat`] knows.
    pub has_alt_streams: bool,
    pub times: Times,
    pub attrs: Attrs,
    pub reparse: Option<Reparse>,
}

impl FileInfo {
    pub fn is_dir(&self) -> bool {
        self.attrs.contains(Attrs::DIRECTORY)
    }

    /// A symbolic link, junction, cloud placeholder or other reparse point:
    /// never walked into and never merged into (PLAN §5.4).
    pub fn is_link_or_placeholder(&self) -> bool {
        self.reparse.is_some() || self.attrs.contains(Attrs::PLACEHOLDER)
    }
}

/// How far a copy's modified time may sit from its source's: FAT keeps
/// two-second steps.
pub const TIME_TOLERANCE_SECS: u64 = 2;

/// Whether two dates are the same to every volume.
pub fn same_time(one: i64, other: i64) -> bool {
    one.abs_diff(other) <= TIME_TOLERANCE_SECS
}

/// What to say of a copy with a creation date of its own. No move is held back for it:
/// some volumes store no such date, and the report names it.
pub fn creation_date_lost(source: &FileInfo, copy: &FileInfo) -> Option<String> {
    (!same_time(source.times.created, copy.times.created)).then(|| CREATION_DATE_LOST.to_string())
}

/// How every report of a lost creation date begins, an implementation's own included.
pub const CREATION_DATE_LOST: &str = "the copy did not keep its creation date";

/// Whether a verified copy kept what a content comparison cannot see. A move
/// checks this before its source may go: "nothing is discarded silently during a
/// move" (PLAN §5.4). The creation date is not among it; see
/// [`creation_date_lost`].
pub fn metadata_kept(source: &FileInfo, copy: &FileInfo) -> Result<(), String> {
    metadata_lost(source, copy)
        .into_iter()
        .next()
        .map_or(Ok(()), Err)
}

/// Everything [`metadata_kept`] looks at that the copy did not keep. A plain copy leaves its
/// source in place, so it finishes and its report names each of these.
pub fn metadata_lost(source: &FileInfo, copy: &FileInfo) -> Vec<String> {
    let mut lost = attributes_changed("copy", source.attrs, copy.attrs);
    if source.attrs.contains(Attrs::ENCRYPTED) && !copy.attrs.contains(Attrs::ENCRYPTED) {
        lost.push("the copy is not encrypted and its source is".to_string());
    }
    if !same_time(source.times.modified, copy.times.modified) {
        lost.push("the copy did not keep the modified date".to_string());
    }
    lost
}

/// What a folder does not show after it was given `times` and `attrs`.
pub fn folder_info_lost(times: Times, attrs: Attrs, now: &FileInfo) -> Vec<String> {
    let mut lost = attributes_changed("folder", attrs, now.attrs);
    for (wanted, actual, name) in [
        (times.created, now.times.created, "creation"),
        (times.modified, now.times.modified, "modified"),
    ] {
        if !same_time(wanted, actual) {
            lost.push(format!("the folder did not keep its {name} date"));
        }
    }
    lost
}

fn attributes_changed(what: &str, wanted: Attrs, actual: Attrs) -> Vec<String> {
    [
        (Attrs::READONLY, "read-only"),
        (Attrs::HIDDEN, "hidden"),
        (Attrs::SYSTEM, "system"),
    ]
    .into_iter()
    .filter(|(attr, _)| wanted.contains(*attr) != actual.contains(*attr))
    .map(|(_, name)| format!("the {what} did not keep the {name} attribute"))
    .collect()
}

/// Whether two paths reach one file: a link or a second name for a drive makes a file look
/// like a copy of itself. By identity, or by where the paths really lead when neither
/// volume has any. A file with an identity is never one without.
pub fn same_file(
    fs: &mut dyn Fs,
    one: (&Path, Option<FileIdentity>),
    other: (&Path, Option<FileIdentity>),
) -> io::Result<bool> {
    match (one.1, other.1) {
        (Some(one), Some(other)) => Ok(one == other),
        (None, None) => Ok(fs.final_path(one.0)? == fs.final_path(other.0)?),
        _ => Ok(false),
    }
}

/// A child as enumeration returns it: the name and the metadata read in the same
/// call. Named streams are the exception: Windows cannot list them, so the planner
/// asks [`Fs::stat`] where they matter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    /// The real name is not valid Unicode and `name` only resembles it. No path
    /// built from it reaches the file, so the planner refuses the item by name.
    pub name_is_approximate: bool,
    pub info: FileInfo,
    /// The bytes that the primary stream takes up on the disk, as the listing says.
    pub on_disk: u64,
}

/// A content fingerprint: everything the operation must keep, digested. On the
/// fake this covers the primary stream and every named stream; the production
/// adapter uses Windows' SHA-256 (BCrypt) per §5.6.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentFingerprint(pub Vec<u8>);

/// An open handle that holds a file against modification and deletion while
/// sharing read only (PLAN §5.4, cross-volume move). Deleting goes through the
/// handle, so a different file that took the name cannot be deleted instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    /// What the held file is, or `None` where the volume has no identities. The
    /// hold is a handle either way: content read under it is this file's.
    pub identity: Option<FileIdentity>,
    /// Which of the implementation's open handles this is.
    pub id: u64,
}

/// How the copy should proceed, returned by the progress callback each time the
/// implementation reports (the CopyFile2 callback's control slot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    /// `COPYFILE2_PROGRESS_CANCEL`: the implementation deletes the partial
    /// destination file. A cancel that arrives on the last callback still counts
    /// as a cancel; the engine stats the destination afterwards instead of
    /// assuming either way.
    Cancel,
}

/// A journal line to write from inside a copy; see [`CopyProgress::journal_line`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalLine {
    /// The journal, open in the same [`Fs`].
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    /// Push the journal to the device as well ([`Fs::journal_flush`]).
    pub flush: bool,
}

/// What the implementation reports during one file copy. The engine's reporter
/// records the destination identity the first stream carries — that identity comes
/// from the destination handle, taken when the first stream starts (PLAN §5.4).
pub trait CopyProgress {
    fn destination_identity(&mut self, _identity: FileIdentity) {}
    /// Asked for once, right after [`Self::destination_identity`] and before any content
    /// is written: the line that says whose the destination is. The implementation
    /// appends it to the journal there and then, so that a process that dies in the middle
    /// of the file has said so, and answers with [`Self::journal_written`].
    fn journal_line(&mut self) -> Option<JournalLine> {
        None
    }
    fn journal_written(&mut self, _result: io::Result<()>) {}
    /// Bytes of the primary stream copied so far. The chunk callback in the real
    /// adapter does no allocation, formatting, journal write or UI message.
    fn progress(&mut self, _copied: u64, _total: u64) {}
    /// Something the finished copy could not keep, in plain words. Called after the
    /// copy, never from the chunk callback.
    fn lost(&mut self, _what: &str) {}
    fn flow(&mut self) -> Flow {
        Flow::Continue
    }
}

/// What a rename does about another program that has the file open. It is never forced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Patience {
    /// It fails at once.
    None,
    /// It is given a moment: a virus scanner opens a file as soon as it is written, and is
    /// done with it soon.
    ForAMoment,
}

/// Every disk call the operation engine makes (PLAN §5.4: "every disk call behind
/// a trait, the real disk as one implementation and a fake that can fail at any
/// step as the other").
///
/// Calls are synchronous and ordered; in M3 one worker drives them. The journal
/// sits behind the same trait so a fault can hit the journal and the disk alike,
/// and a journal write or flush failure stops destructive work.
pub trait Fs {
    /// The Recycle Bin of the volumes this reaches, if it can use one.
    fn bin(&mut self) -> Option<&mut dyn super::bin::Bin> {
        None
    }

    // ---- reads (planning, execution rechecks, verification) ----

    /// One entry's metadata and identity: a link's own, never its target's.
    /// Errors with `NotFound` when absent.
    fn stat(&mut self, path: &Path) -> io::Result<FileInfo>;

    /// A directory's children, with each child's metadata read in the same call,
    /// named streams excepted (see [`DirEntry`]).
    fn read_dir(&mut self, path: &Path) -> io::Result<Vec<DirEntry>>;

    /// The volume an existing path's content sits on, with its capabilities and
    /// free space. Links are followed: a folder that is a mount point answers for
    /// the volume mounted there, because that is where a write would land. Errors
    /// with `NotFound` when the path does not exist.
    fn volume(&mut self, path: &Path) -> io::Result<VolumeInfo>;

    /// Where an existing path really is, with every link followed.
    fn final_path(&mut self, path: &Path) -> io::Result<PathBuf>;

    /// Everything an operation must keep, digested: the primary stream and every
    /// named stream. Reads the file's current contents.
    fn fingerprint(&mut self, path: &Path) -> io::Result<ContentFingerprint>;

    // ---- mutations ----

    /// Create one directory. An existing entry (of either kind) errors with
    /// `AlreadyExists`; nothing is replaced. The new folder's identity, or `None`
    /// where the volume has none to compare.
    fn create_dir(&mut self, path: &Path) -> io::Result<Option<FileIdentity>>;

    /// Copy one file, created exclusively at `destination` (`COPY_FILE_FAIL_IF_EXISTS`;
    /// straight to the real name for new files, owner decision of 2026-12-20).
    ///
    /// Progress reports through `progress`; its [`Flow::Cancel`] deletes the
    /// partial file, as `COPYFILE2_PROGRESS_CANCEL` does — a cancel on the last
    /// callback included. Alternate streams, attributes and times are kept where
    /// the destination volume can represent them; security descriptors are not
    /// copied. After `Ok` the destination is complete as cached data; durability
    /// comes only from [`Fs::flush`], which the engine calls before any
    /// destructive step that relies on this copy.
    fn copy_file(
        &mut self,
        source: &Path,
        destination: &Path,
        progress: &mut dyn CopyProgress,
    ) -> io::Result<()>;

    /// Rename without replacing (`FILE_RENAME_INFO` without `ReplaceIfExists`).
    /// A target name that any entry already occupies errors with `AlreadyExists`,
    /// except a case-only rename of the same entry on an insensitive volume.
    ///
    /// The volume writes it to the device in its own time: a power cut can still take it
    /// back, long after a journal elsewhere said that it was done.
    fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()>;

    /// The same, and the new name is on the device before this returns. For a rename that
    /// something rests on: the end of a source or of an old file.
    fn rename_durably(&mut self, from: &Path, to: &Path, patience: Patience) -> io::Result<()>;

    /// Push a file's cached contents to the device; the result is checked
    /// (`FlushFileBuffers`). Ordinary copies do not call this.
    fn flush(&mut self, path: &Path) -> io::Result<()>;

    /// Open the file and hold it against modification and deletion while sharing
    /// read only. The hold lasts until [`Fs::remove_via`] or the end of the job.
    fn hold(&mut self, path: &Path) -> io::Result<Hold>;

    /// Open the file and hold it against modification and deletion while it is copied or
    /// verified. Everybody may go on reading it, and so may this `Fs`. It ends with
    /// [`Fs::release_hold`], and nothing is deleted through it: [`Fs::hold`] fails while it
    /// stands. Errors when another program has the file open to write or delete it.
    fn hold_to_read(&mut self, path: &Path) -> io::Result<Hold>;

    /// Delete the file the hold references, by identity, not by name: a different
    /// file that took the name in the meantime stays (PLAN §5.4). Errors when the
    /// held file is already gone.
    fn remove_via(&mut self, hold: &Hold) -> io::Result<()>;

    /// Release a hold before the job ends: a failed, cancelled or finished job
    /// must not leave the file held (the real adapter closes its handle here).
    fn release_hold(&mut self, hold: Hold);

    /// Remove a directory only while it is still empty, a read-only one included.
    /// A child that appeared during the operation errors with `DirectoryNotEmpty`
    /// and survives. A link that took the directory's name is refused.
    fn remove_dir_if_empty(&mut self, path: &Path) -> io::Result<()>;

    /// Apply recorded times and attributes ([`Attrs::KEPT_BY_FOLDERS`]) to a
    /// directory after its contents are in place (PLAN §5.4: "folder attributes and
    /// times are applied after their contents"). A link is refused.
    fn set_dir_info(&mut self, path: &Path, times: Times, attrs: Attrs) -> io::Result<()>;

    // ---- journal storage (the same fault surface as the disk) ----

    /// Create the journal file, exclusively owned by this process while open.
    /// A second exclusive open errors with `AlreadyExists`.
    fn journal_open(&mut self, path: &Path) -> io::Result<()>;

    /// Whether everything in `partial` is also in `source`: each block of its content
    /// and of its named streams is the source's block or still zeros. True for what an
    /// interrupted copy leaves behind, whatever was cut off or never reached the disk,
    /// and false for a file someone has worked in since.
    fn adds_nothing(&mut self, partial: &Path, source: &Path) -> io::Result<bool>;

    /// Take exclusive ownership of an existing journal before recovering or undoing
    /// it, for as long as this `Fs` lives. Errors with `ResourceBusy` while another
    /// process owns it: that job is still running. A journal this `Fs` already owns
    /// is simply its own. What is claimed can be appended to.
    fn journal_claim(&mut self, path: &Path) -> io::Result<()>;

    /// Append one prepared, checksummed line to the journal. The bytes reach the
    /// file immediately; durability comes from [`Fs::journal_flush`].
    fn journal_append(&mut self, path: &Path, line: &[u8]) -> io::Result<()>;

    /// Push appended journal lines to the device.
    fn journal_flush(&mut self, path: &Path) -> io::Result<()>;

    /// Read every line a fresh process would see. Stops at a torn tail: the last
    /// line may be truncated by a crash mid-append, and the engine's checksum
    /// parse drops it. A same-process read also sees appended but unflushed
    /// lines — only a crash loses those.
    fn journal_read(&mut self, path: &Path) -> io::Result<Vec<Vec<u8>>>;
}
