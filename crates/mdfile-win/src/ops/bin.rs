//! The Recycle Bin of the real disk (PLAN §5.4, "The bin" and "Bin policy and recovery").
//!
//! Windows puts items in, through the helper process ([`crate::shell_host`]). Everything
//! else here only needs the bin's folder, `<volume>\$Recycle.Bin\<account>`, and works on
//! exactly one item at a time:
//!
//! - **Recycle.** The helper's answer is a claim. An item becomes a ticket only after it
//!   was opened under the name Windows gave, in this account's bin of its own volume, and
//!   has the identity it had before.
//! - **Find.** The bin's entries are listed with their identities, and the record beside a
//!   match says where it came from.
//! - **Restore.** The item is opened, proven by its identity and renamed through that
//!   handle, without replacing. The shell's own restore is not used: it takes an item by
//!   its name, and asks or replaces when the place is taken.
//! - **Clear.** The record of a restored item is opened with nobody else on it, has to
//!   say what the ticket says, and is deleted through that handle, only while its item is
//!   gone from the bin.
//!
//! The settings are read from the registry as Explorer writes them. How much the bin
//! holds comes from its records. Both are estimates: Windows decides, and the helper stops
//! it when it decides to delete.
//!
//! Known gaps: a bin's sizes come from what each record says and not from the disk; an
//! open window of the bin may list a restored item until it is refreshed; only fixed
//! drives count as having a bin, although Windows gives some others one.

use super::WinFs;
use super::reads::{
    HandleGuard, final_path_of, identity_of_handle, io_error_from_last_error, open_followed_handle,
    open_query_handle, refuse_link, to_wide, volume_root,
};
use super::writes::{delete_held, io_error_from_win32_write, open_shared, set_rename_info};
use crate::bin_record::{self, BinRecord, same_path};
use crate::shell_host::protocol::{Answer, Item, MAX_PATH_UNITS, State};
#[cfg(test)]
use crate::shell_host::recycle::How;
use crate::shell_host::{HostFault, ShellHost, again};
use mdfile_core::ops::bin::{
    Bin, BinFault, BinRoom, BinState, BinTicket, MAX_BATCH, RecycleItem, Recycled,
};
use mdfile_core::ops::fs::{FileIdentity, FileInfo, VolumeId};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, GENERIC_READ, LocalFree, MAX_PATH,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

/// Who asks Windows to recycle.
pub(crate) enum Recycler {
    /// The helper process.
    Host(ShellHost),
    /// This process, on a thread of its own: the same code without the pipes.
    #[cfg(test)]
    Here(How),
    /// Answers without asking Windows.
    #[cfg(test)]
    Scripted(Box<Script>),
}

#[cfg(test)]
type Script = dyn FnMut(&[Item]) -> Result<Vec<Answer>, HostFault>;

impl Recycler {
    fn recycle(
        &mut self,
        items: Vec<Item>,
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Answer>, HostFault> {
        match self {
            Recycler::Host(host) => host.recycle(items, go_on),
            #[cfg(test)]
            Recycler::Here(how) => Ok(recycled_here(items, *how, || true).0),
            #[cfg(test)]
            Recycler::Scripted(answer) => answer(&items),
        }
    }
}

/// Have Windows recycle the items on a thread of this process. Also when it got further.
#[cfg(test)]
pub(super) fn recycled_here(
    items: Vec<Item>,
    how: How,
    go_on: impl Fn() -> bool + Send + 'static,
) -> (Vec<Answer>, Vec<std::time::Duration>) {
    let work = move || {
        let started = std::time::Instant::now();
        let moves = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let count = std::rc::Rc::clone(&moves);
        let shell = crate::shell_host::recycle::Shell {
            disk: std::rc::Rc::new(std::cell::RefCell::new(WinFs::new())),
            moving: Box::new(move || count.borrow_mut().push(started.elapsed())),
            go_on: Box::new(go_on),
            how,
        };
        let answers = crate::shell_host::recycle::recycle(&items, shell);
        // For the log, when a test fails or looks into what Windows does.
        println!("Windows, {how:?}: {}", said(&answers));
        (answers, moves.take())
    };
    std::thread::spawn(work).join().expect("no panic")
}

#[cfg(test)]
pub(super) fn said(answers: &[Answer]) -> String {
    let one = |answer: &Answer| format!("{:?} {:#010x}", answer.state, answer.code);
    answers.iter().map(one).collect::<Vec<_>>().join(", ")
}

impl Bin for WinFs {
    fn bin_room(&mut self, path: &Path) -> io::Result<BinRoom> {
        let handle = HandleGuard(open_query_handle(path)?);
        let volume = identity_of_handle(handle.0)
            .ok_or_else(|| io::Error::other("this volume cannot tell its files apart"))?
            .volume;
        let root = volume_root(&final_path_of(handle.0)?)?;
        Ok(BinRoom {
            volume,
            state: self.bin_state(&root)?,
        })
    }

    fn recycle(
        &mut self,
        items: &[RecycleItem],
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Recycled>, BinFault> {
        if items.len() > MAX_BATCH {
            return Err(BinFault::NotSent(
                "too many items for one batch".to_string(),
            ));
        }
        // A name the shell would read differently ends the batch before it: what comes
        // after it is not reached.
        let sent: Vec<Item> = items
            .iter()
            .map_while(|item| {
                Some(Item {
                    path: shell_path(&item.path)?,
                    volume: item.identity.volume.0,
                    file: item.identity.file,
                })
            })
            .collect();
        let sendable = sent.len();
        // An item that was asked for again, and that nothing was heard of since.
        let mut silent = None;
        let answers = if sent.is_empty() {
            Vec::new()
        } else {
            let recycler = match &mut self.recycler {
                Some(recycler) => recycler,
                none => {
                    let host = ShellHost::this_program()
                        .map_err(|error| BinFault::NotSent(error.to_string()))?;
                    none.insert(Recycler::Host(host))
                }
            };
            let mut answers = recycler.recycle(sent.clone(), go_on).map_err(as_fault)?;
            // The items behind it were not reached; the engine sends them.
            if let Some(index) =
                again::refused(&answers).filter(|index| is_folder(&items[*index].path))
            {
                let asked = again::ask(&mut answers[index], &again::PAUSES, go_on, |go_on| {
                    recycler.recycle(vec![sent[index].clone()], go_on)
                });
                silent = asked.err().map(|no_answer| (index, no_answer));
            }
            answers
        };
        let all_done = answers.iter().all(|answer| answer.state == State::Recycled);
        let mut results: Vec<Recycled> = items
            .iter()
            .zip(answers)
            .enumerate()
            .map(|(index, (item, answer))| match &silent {
                Some((of, no_answer)) if *of == index => Recycled::NoAnswer {
                    reason: no_answer.reason.clone(),
                    ended: no_answer.ended,
                },
                _ => self.outcome(item, answer),
            })
            .collect();
        for index in sendable..items.len() {
            results.push(if index == sendable && all_done {
                let why = "Windows' shell has no way to name it";
                Recycled::Stopped(why.to_string())
            } else {
                Recycled::NotReached
            });
        }
        Ok(results)
    }

    fn find_recycled(&mut self, item: &RecycleItem) -> io::Result<Option<BinTicket>> {
        let bin = BinFolder::on_volume(&item.path, item.identity.volume)?;
        let entries = match self.read_dir_impl(&bin.path) {
            Ok(entries) => entries,
            // Nothing was ever recycled there.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        for entry in entries {
            if entry.info.identity != Some(item.identity) {
                continue;
            }
            let Some(record_name) = bin_record::record_name(&entry.name) else {
                continue;
            };
            let deleted = match read_record(&bin.path.join(record_name)) {
                // Another name of the same file: somebody deleted that one.
                Ok(Some(record)) if !came_from(&record, &item.path) => continue,
                Ok(record) => record.map(|record| record.deleted),
                Err(error) => return Err(error),
            };
            return Ok(Some(BinTicket {
                identity: item.identity,
                original: item.path.clone(),
                payload: entry.name,
                deleted,
            }));
        }
        Ok(None)
    }

    fn in_bin(&mut self, ticket: &BinTicket) -> io::Result<bool> {
        let payload = BinFolder::for_ticket(ticket)?.payload(ticket)?;
        match open_query_handle(&payload).map(HandleGuard) {
            Ok(handle) => Ok(identity_of_handle(handle.0) == Some(ticket.identity)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn restore(&mut self, ticket: &BinTicket, to: &Path) -> io::Result<()> {
        let payload = BinFolder::for_ticket(ticket)?.payload(ticket)?;
        let handle = open_shared(
            &payload,
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?;
        if identity_of_handle(handle.0) != Some(ticket.identity) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the bin has another item under that name",
            ));
        }
        set_rename_info(handle.0, to, false).map_err(|code| match code {
            ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS => {
                io::Error::new(io::ErrorKind::AlreadyExists, "the name is taken")
            }
            code => io_error_from_win32_write(code),
        })
    }

    fn clear_record(&mut self, ticket: &BinTicket) -> io::Result<()> {
        let bin = BinFolder::for_ticket(ticket)?;
        let payload = bin.payload(ticket)?;
        let name = bin_record::record_name(&ticket.payload).ok_or_else(not_a_payload)?;
        let opened = std::fs::OpenOptions::new()
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(bin.path.join(name));
        let mut record = match opened {
            Ok(record) => record,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        refuse_link(record.as_raw_handle())?;
        let says_the_same = parse_record(&mut record)?.is_some_and(|record| {
            Some(record.deleted) == ticket.deleted && came_from(&record, &ticket.original)
        });
        if !says_the_same {
            return Err(io::Error::other("the record is another item's"));
        }
        // Looked at last, with the record held: whoever puts an item there writes it anew.
        match open_query_handle(&payload).map(HandleGuard) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(io::Error::other("its item is still in the bin")),
        }
        delete_held(record.as_raw_handle())
    }
}

fn as_fault(fault: HostFault) -> BinFault {
    match fault {
        HostFault::NotSent(reason) => BinFault::NotSent(reason),
        HostFault::Unknown { reason, ended } => BinFault::Unknown { reason, ended },
    }
}

fn is_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_dir())
}

/// Whether two paths lead to one folder, whatever names they use for it.
fn same_folder(one: &Path, other: &Path) -> bool {
    let identity = |path: &Path| {
        let handle = open_followed_handle(path).map(HandleGuard).ok()?;
        identity_of_handle(handle.0)
    };
    same_path(&wide(one), &wide(other))
        || identity(one).is_some_and(|found| identity(other) == Some(found))
}

impl WinFs {
    /// Turn what Windows said into what is so.
    fn outcome(&mut self, item: &RecycleItem, answer: Answer) -> Recycled {
        // The helper stopped it, unless Windows calls it done all the same.
        let stopped = |why: &str| {
            if answer.code < 0 {
                Recycled::Stopped(why.to_string())
            } else {
                Recycled::Refused(why.to_string())
            }
        };
        match answer.state {
            State::Recycled => match self.ticket(item, &answer.place) {
                Ok(ticket) => Recycled::Done(ticket),
                Err(why) => Recycled::Unknown(format!("what Windows put in the bin: {why}")),
            },
            State::NotReached => Recycled::NotReached,
            // It is there, and the batch has ended: it may go again. The engine looks too.
            State::Interrupted
                if self
                    .stat_impl(&item.path)
                    .is_ok_and(|info| info.identity == Some(item.identity)) =>
            {
                Recycled::NotReached
            }
            State::Unclear | State::Interrupted => Recycled::Unknown(format!(
                "Windows did not say what became of it ({:#010x})",
                answer.code
            )),
            State::WouldBePermanent => stopped("Windows would have deleted it for good"),
            // The item was gone from its place before Windows was asked for a yes, so
            // whatever Windows reports is not about the item.
            State::Exchanged => Recycled::Stopped("another file has its name now".to_string()),
            State::Strayed => stopped("Windows would have taken it apart"),
            State::NoRoom => stopped("the Recycle Bin has no room for it any more"),
            State::Unchecked => {
                stopped("it could not be checked against the Recycle Bin right before the delete")
            }
            State::InUse => stopped("another program has it open"),
            State::Misread => stopped("Windows' shell takes its path for another one"),
            State::NotAsked => Recycled::Stopped(reason(answer.code)),
            State::Failed => Recycled::Refused(reason(answer.code)),
        }
    }

    /// The ticket for an item that Windows says is at `place`, once it is seen there.
    fn ticket(&mut self, item: &RecycleItem, place: &[u16]) -> io::Result<BinTicket> {
        let place = PathBuf::from(OsString::from_wide(place));
        let bin = BinFolder::on_volume(&item.path, item.identity.volume)?;
        let in_the_bin = place
            .parent()
            .is_some_and(|folder| same_folder(folder, &bin.path));
        let payload = place
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|_| in_the_bin)
            .ok_or_else(|| io::Error::other(format!("it is at {}", place.display())))?;
        let record_name = bin_record::record_name(payload).ok_or_else(not_a_payload)?;
        let handle = HandleGuard(open_query_handle(&bin.path.join(payload))?);
        if identity_of_handle(handle.0) != Some(item.identity) {
            return Err(io::Error::other("it is another file"));
        }
        // Without its record the item is safe all the same: only the bin's window needs it.
        let deleted = read_record(&bin.path.join(record_name))
            .ok()
            .flatten()
            .filter(|record| came_from(record, &item.path))
            .map(|record| record.deleted);
        Ok(BinTicket {
            identity: item.identity,
            original: item.path.clone(),
            payload: payload.to_string(),
            deleted,
        })
    }

    fn bin_state(&mut self, root: &Path) -> io::Result<BinState> {
        let wide = root_name(root);
        // SAFETY: a terminated path that ends in a separator.
        if unsafe { GetDriveTypeW(wide.as_ptr()) } != DRIVE_FIXED {
            return Ok(BinState::Missing);
        }
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if setting(hive, POLICIES, "NoRecycleFiles")? == Some(1) {
                return Ok(BinState::Off);
            }
        }
        let volume = format!(r"{SETTINGS}\{}", volume_guid(&wide)?);
        if setting(HKEY_CURRENT_USER, &volume, "NukeOnDelete")? == Some(1) {
            return Ok(BinState::Off);
        }
        // Windows writes the setting when it first needs it. Until then its default is
        // from 5 % of a large drive to 10 % of a small one: the lower of the two.
        let mut capacity = match setting(HKEY_CURRENT_USER, &volume, "MaxCapacity")? {
            Some(megabytes) => u64::from(megabytes) << 20,
            None => total_bytes(&wide)? / 20,
        };
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(percent) = setting(hive, POLICIES, "RecycleBinSize")? {
                let limit = total_bytes(&wide)? / 100 * u64::from(percent.min(100));
                capacity = capacity.min(limit);
            }
        }
        let bin = BinFolder::on(root)?;
        Ok(BinState::Open {
            capacity,
            held: self.held(&bin)?,
        })
    }

    /// What the bin's records say its items hold. A record without its item, as a restore
    /// leaves behind, holds nothing. One that cannot be read counts what its item's own
    /// entry says, which is nothing for a folder.
    fn held(&mut self, bin: &BinFolder) -> io::Result<u64> {
        let entries = match self.read_dir_impl(&bin.path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error),
        };
        let by_name: HashMap<&str, &FileInfo> = entries
            .iter()
            .map(|entry| (entry.name.as_str(), &entry.info))
            .collect();
        let before = self.bin_sizes.remove(&bin.path).unwrap_or_default();
        let mut now = RecordSizes::new();
        let mut held = 0u64;
        for entry in &entries {
            let Some(record) = bin_record::record_name(&entry.name) else {
                continue;
            };
            // Windows writes a record once. The same file of the same date says the same.
            let key = by_name
                .get(record.as_str())
                .and_then(|info| Some((info.identity?, info.times.modified)));
            let known = key.and_then(|key| before.get(&key).copied());
            let read = || {
                let record = read_record(&bin.path.join(&record)).ok().flatten();
                record.map(|record| record.size)
            };
            let size = known.or_else(read);
            if let (Some(key), Some(size)) = (key, size) {
                now.insert(key, size);
            }
            held = held.saturating_add(size.unwrap_or(entry.info.size));
        }
        self.bin_sizes.insert(bin.path.clone(), now);
        Ok(held)
    }
}

/// What the records of one bin said, by the record file and its date: a job looks at the
/// bin before every batch, and opening every record again each time takes longer the more
/// it has put there.
pub(super) type RecordSizes = HashMap<(FileIdentity, i64), u64>;

/// The name of a volume's root as the calls about volumes take it, which insist on the
/// separator at its end. A path loses that one when the volume is mounted in a folder.
fn root_name(root: &Path) -> Vec<u16> {
    let mut wide = to_wide(root);
    wide.pop();
    if wide.last() != Some(&u16::from(b'\\')) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(0);
    wide
}

/// This account's bin on one volume.
struct BinFolder {
    path: PathBuf,
}

impl BinFolder {
    fn on(root: &Path) -> io::Result<BinFolder> {
        let bin = root.join("$Recycle.Bin");
        let path = bin.join(account()?);
        // A link in either's place would lead to somebody else's files.
        for folder in [&bin, &path] {
            match open_query_handle(folder).map(HandleGuard) {
                Ok(handle) => refuse_link(handle.0)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(BinFolder { path })
    }

    /// The bin of the volume that `path` is on, whether or not `path` is still there, if that
    /// volume is there and is the one that is meant: another one may have its letter now.
    fn on_volume(path: &Path, meant: VolumeId) -> io::Result<BinFolder> {
        let not_there =
            |error: io::Error| io::Error::other(format!("its drive is not there: {error}"));
        let root = volume_root(path).map_err(not_there)?;
        // A volume mounted in a folder is behind that folder, which is a link to it.
        let handle = HandleGuard(open_followed_handle(&root).map_err(not_there)?);
        if identity_of_handle(handle.0).map(|identity| identity.volume) != Some(meant) {
            return Err(io::Error::other("another drive has its drive's letter now"));
        }
        BinFolder::on(&root)
    }

    fn for_ticket(ticket: &BinTicket) -> io::Result<BinFolder> {
        BinFolder::on_volume(&ticket.original, ticket.identity.volume)
    }

    fn payload(&self, ticket: &BinTicket) -> io::Result<PathBuf> {
        bin_record::record_name(&ticket.payload)
            .map(|_| self.path.join(&ticket.payload))
            .ok_or_else(not_a_payload)
    }
}

fn not_a_payload() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "this is no name of an item in the Recycle Bin",
    )
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().collect()
}

/// Whether a record names `path` as the place its item was at. The shell may have written
/// other names for the folders on the way: long ones for short ones, or the reverse for a
/// path that is too long for it. They are asked which folder they are. The item is gone, so
/// its own short name in such a path is taken as it is. Whoever asks knows the item by its
/// identity or its date as well.
fn came_from(record: &BinRecord, path: &Path) -> bool {
    if record.came_from(&wide(path)) {
        return true;
    }
    let written = PathBuf::from(OsString::from_wide(&record.original));
    let (Some(folder), Some(name)) = (written.parent(), written.file_name()) else {
        return false;
    };
    let same_name = path
        .file_name()
        .is_some_and(|own| same_path(&wide(Path::new(own)), &wide(Path::new(name))));
    let short = wide(path).len() >= MAX_PATH as usize && name.as_encoded_bytes().contains(&b'~');
    (same_name || short) && path.parent().is_some_and(|own| same_folder(own, folder))
}

/// `None` when there is no record at all.
fn read_record(path: &Path) -> io::Result<Option<BinRecord>> {
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    let mut record = match opened {
        Ok(record) => record,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    refuse_link(record.as_raw_handle())?;
    parse_record(&mut record)?
        .map(Some)
        .ok_or_else(|| io::Error::other("the bin's record cannot be read"))
}

fn parse_record(record: &mut std::fs::File) -> io::Result<Option<BinRecord>> {
    let mut bytes = Vec::new();
    record
        .take(bin_record::MAX_BYTES as u64)
        .read_to_end(&mut bytes)?;
    Ok(BinRecord::parse(&bytes))
}

/// The path as the shell takes it: `C:\…`, in one piece. `None` when it is of another kind
/// or has a name in it that means something else there, like one with a dot at its end.
fn shell_path(path: &Path) -> Option<Vec<u16>> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    // `C:name` is in whatever folder is the drive's current one.
    if !path.has_root() {
        return None;
    }
    let mut out: Vec<u16> = vec![u16::from(letter), u16::from(b':')];
    for part in parts {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                let bytes = name.as_encoded_bytes();
                let stem = bytes.split(|byte| *byte == b'.').next().unwrap_or_default();
                let device = std::str::from_utf8(stem)
                    .is_ok_and(mdfile_core::address::is_windows_reserved_device_name);
                if device
                    || matches!(bytes.last(), None | Some(b'.' | b' '))
                    || bytes
                        .iter()
                        .any(|byte| *byte < 32 || b"\":/*?<>|".contains(byte))
                {
                    return None;
                }
                out.push(u16::from(b'\\'));
                out.extend(name.encode_wide());
            }
            _ => return None,
        }
    }
    (out.len() > 3 && out.len() <= MAX_PATH_UNITS).then_some(out)
}

/// `{…}`, as the bin's settings name a volume.
fn volume_guid(root: &[u16]) -> io::Result<String> {
    let mut name = [0u16; 64];
    // SAFETY: a terminated root and a buffer that is passed with its own length.
    let named = unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    if named == 0 {
        return Err(io_error_from_last_error());
    }
    let name = String::from_utf16_lossy(&name);
    name.find('{')
        .zip(name.find('}'))
        .and_then(|(from, to)| name.get(from..=to))
        .map(str::to_string)
        .ok_or_else(|| io::Error::other("this volume has no name of its own"))
}

fn total_bytes(root: &[u16]) -> io::Result<u64> {
    let mut total = 0;
    // SAFETY: a terminated root and one valid place; the others are not asked for.
    let told = unsafe {
        GetDiskFreeSpaceExW(
            root.as_ptr(),
            std::ptr::null_mut(),
            &mut total,
            std::ptr::null_mut(),
        )
    };
    if told == 0 {
        return Err(io_error_from_last_error());
    }
    Ok(total)
}

/// A number in the registry. `None` when it is not set; one of another kind is an error,
/// as nobody can say then what the owner chose.
fn setting(hive: HKEY, key: &str, name: &str) -> io::Result<Option<u32>> {
    let terminated = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, value) = (terminated(key), terminated(name));
    let mut number = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: terminated names, and a place of exactly the size that is passed.
    let result = unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(number).cast(),
            &mut size,
        )
    };
    match result {
        ERROR_SUCCESS => Ok(Some(number)),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        code => Err(io::Error::other(format!(
            "the Recycle Bin's setting {name} cannot be read (error {code})"
        ))),
    }
}

/// This process's account, as `S-1-5-…`: the name of its folder in every bin.
fn account() -> io::Result<String> {
    // SAFETY: the token is closed once, the buffer is aligned for the struct it starts with
    // and passed with its size, and the text is Windows' own until it is given back.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io_error_from_last_error());
        }
        let mut user = [0u64; 32];
        let mut needed = 0;
        let told = GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut needed,
        );
        let error = io_error_from_last_error();
        CloseHandle(token);
        if told == 0 {
            return Err(error);
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io_error_from_last_error());
        }
        let length = (0..).take_while(|at| *text.add(*at) != 0).count();
        let account = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(account)
    }
}

/// Why Windows did not recycle an item, in words. The system has none for the shell's own
/// codes.
fn reason(code: i32) -> String {
    use windows_sys::Win32::UI::Shell as shell;
    let known = match code {
        shell::COPYENGINE_E_SHARING_VIOLATION_SRC => "another program has it open",
        shell::COPYENGINE_E_ACCESS_DENIED_SRC => "access to it is denied",
        shell::COPYENGINE_E_ACCESS_DENIED_DEST => "access to the Recycle Bin is denied",
        shell::COPYENGINE_E_REQUIRES_ELEVATION => "it needs administrator rights",
        shell::COPYENGINE_E_PATH_NOT_FOUND_SRC => "it is no longer there",
        shell::COPYENGINE_E_PATH_TOO_DEEP_SRC
        | shell::COPYENGINE_E_PATH_TOO_DEEP_DEST
        | shell::COPYENGINE_E_RECYCLE_PATH_TOO_LONG => "its path is too long for the Recycle Bin",
        shell::COPYENGINE_E_RECYCLE_SIZE_TOO_BIG => "it is too large for the Recycle Bin",
        shell::COPYENGINE_E_RECYCLE_FORCE_NUKE | shell::COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => {
            "this drive's Recycle Bin is not available"
        }
        shell::COPYENGINE_E_BLOCKED_BY_EDP_POLICY | shell::COPYENGINE_E_BLOCKED_BY_DLP_POLICY => {
            "a policy on this PC does not allow it"
        }
        _ => return format!("Windows could not move it to the Recycle Bin ({code:#010x})"),
    };
    known.to_string()
}

/// The bin's folder, for tests that look into it.
#[cfg(test)]
pub(super) fn folder_of(path: &Path) -> PathBuf {
    let root = volume_root(path).expect("a volume");
    BinFolder::on(&root).expect("a bin folder").path
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_names_that_the_shell_reads_the_same_way_are_sent() {
        let sent =
            |path: &str| shell_path(Path::new(path)).map(|path| String::from_utf16_lossy(&path));
        assert_eq!(sent(r"C:\a b\ş.txt").as_deref(), Some(r"C:\a b\ş.txt"));
        assert_eq!(sent(r"\\?\d:\x").as_deref(), Some(r"D:\x"));
        assert_eq!(sent("C:/a/b").as_deref(), Some(r"C:\a\b"));
        for other in [
            r"C:\",
            r"C:\a.",
            r"C:\a \b",
            r"C:\con\a",
            r"C:\a\nul.txt",
            r"C:\a:stream",
            r"C:a",
            r"C:a\b",
            r"\a",
            r"a\b",
            r"\\server\share\a",
            r"\\?\Volume{0}\a",
            "",
        ] {
            assert_eq!(sent(other), None, "{other}");
        }
        let long = format!(r"C:\{}", r"abcdefghi\".repeat(3_300));
        assert_eq!(sent(&long), None);
    }

    #[test]
    fn the_account_and_the_settings_can_be_read() {
        let account = account().expect("an account");
        assert!(account.starts_with("S-1-"), "{account}");
        assert!(
            setting(HKEY_CURRENT_USER, "Software\\mdfile-no-such-key", "x")
                .expect("a missing key is no error")
                .is_none()
        );
        // A value of another kind is not taken for "not set".
        let version = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        assert!(setting(HKEY_LOCAL_MACHINE, version, "ProductName").is_err());
    }

    /// Records are read once each, and new ones are seen at the next look.
    #[test]
    fn what_a_bin_holds_is_not_read_twice() {
        let folder = std::env::temp_dir().join(format!("mdfile_records_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).expect("a folder that looks like a bin");
        let put = |name: &str, size: u64| {
            std::fs::write(folder.join(format!("$R{name}")), "item").expect("an item");
            let mut record = 2u64.to_le_bytes().to_vec();
            record.extend(size.to_le_bytes());
            record.extend(7u64.to_le_bytes());
            record.extend(2u32.to_le_bytes());
            record.extend([b'a', 0, 0, 0]);
            let path = folder.join(format!("$I{name}"));
            let date = std::fs::metadata(&path).and_then(|record| record.modified());
            std::fs::write(&path, record).expect("a record");
            if let Ok(date) = date {
                let file = std::fs::File::options().write(true).open(&path);
                let file = file.expect("our own file");
                file.set_modified(date).expect("its date back");
            }
        };
        let bin = BinFolder {
            path: folder.clone(),
        };
        let mut fs = WinFs::new();
        put("ONE.txt", 100);
        put("TWO", 20);
        // An item without its record counts as large as it is; a record without its item
        // counts nothing.
        std::fs::write(folder.join("$RBARE"), "four").expect("an item");
        std::fs::write(folder.join("$ILEFT"), "nothing").expect("a leftover");
        assert_eq!(fs.held(&bin).expect("it reads"), 124);
        // Changed behind its back, with the date it had: not opened again.
        put("ONE.txt", 5_000);
        put("THREE", 3);
        assert_eq!(fs.held(&bin).expect("it reads"), 127);
        assert_eq!(WinFs::new().held(&bin).expect("it reads"), 5_027);
        std::fs::remove_file(folder.join("$RONE.txt")).expect("the item goes");
        assert_eq!(fs.held(&bin).expect("it reads"), 27);
        std::fs::remove_dir_all(&folder).expect("our own folder");
    }

    #[test]
    fn a_volumes_name_ends_in_a_separator() {
        let name = |root: &str| {
            let wide = root_name(Path::new(root));
            assert_eq!(wide.last(), Some(&0));
            String::from_utf16(&wide[..wide.len() - 1]).expect("text")
        };
        assert_eq!(name(r"C:\"), r"\\?\C:\");
        // `volume_root` gives a mounted folder with the separator, and `Path` drops it.
        assert_eq!(name(r"C:\mnt\data\"), r"\\?\C:\mnt\data\");
        assert_eq!(name(r"C:\mnt\data"), r"\\?\C:\mnt\data\");
    }

    #[test]
    fn a_ticket_cannot_lead_out_of_the_bin() {
        let bin = BinFolder {
            path: PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1"),
        };
        let ticket = |payload: &str| BinTicket {
            identity: FileIdentity {
                volume: VolumeId(1),
                file: 1,
            },
            original: PathBuf::from(r"C:\a.txt"),
            payload: payload.to_string(),
            deleted: None,
        };
        assert_eq!(
            bin.payload(&ticket("$RABC123.txt")).expect("a plain name"),
            bin.path.join("$RABC123.txt")
        );
        for payload in ["", "$R", r"$R\..\..\a", "$R:s", r"..\a.txt", "a.txt"] {
            assert!(bin.payload(&ticket(payload)).is_err(), "{payload:?}");
        }
    }
}
