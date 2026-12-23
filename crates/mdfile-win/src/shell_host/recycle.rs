//! The Recycle Bin through `IFileOperation`, in the helper (PLAN §5.4, "The bin").
//!
//! The flags and the two checks are those of Yazi's Windows trash code (MIT, © 2023
//! sxyazi, `yazi-fs/src/trash/windows` at `cc02615`): refuse an item in `PreDeleteItem`
//! when Windows would not recycle it, and count it only when `PostDeleteItem` brings the
//! new item in the bin. No code was taken over. What mdfile adds: `PreDeleteItem` also
//! refuses anything that is not the very item that was asked for, so a folder goes as a
//! whole or stays, and `GetAnyOperationsAborted` tells an item Windows never got to from
//! one whose answer went missing.
//!
//! With these flags Windows asks nothing, and deletes for good what it cannot recycle.
//! `PreDeleteItem` is where it says so in advance, but not always: an item larger than its
//! bin comes with the flag that promises to recycle it, and is then deleted (seen on
//! Windows Server 2025, 2026-12-23). So the item is measured against the bin right there,
//! by the engine's own rules ([`Room`]), and a file is held against writers until Windows
//! is done with it. `PostDeleteItem` ends the whole operation as soon as an item went and
//! nothing came into the bin: whatever did that must not get the next one.
//!
//! For a long path the shell may answer with short names in it. The disk then says what
//! they stand for.
//!
//! Windows also ties a saved web page to its folder of pictures and deletes the two
//! together. mdfile deletes what was selected and says what it deleted, so that is off.

use super::com::{
    Apartment, IID_IFILE_OPERATION_PROGRESS_SINK, IID_IUNKNOWN, Operation, ProgressSinkTable, Raw,
    ShellItem, UnknownTable, path_of,
};
use super::protocol::{Answer, Item, State};
use crate::bin_record::same_path;
use crate::ops::WinFs;
use crate::ops::reads::{HandleGuard, final_path_of, identity_of_handle, open_query_handle};
use mdfile_core::ops::fs::{FileIdentity, Fs, VolumeId};
use mdfile_core::ops::plan::NotRecyclable;
use mdfile_core::ops::recycle::{Measure, Room, unfit};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs::File;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows_sys::Win32::Foundation::{
    E_ABORT, E_NOINTERFACE, E_POINTER, ERROR_SHARING_VIOLATION, GENERIC_READ, S_OK,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
};
use windows_sys::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_sys::core::{GUID, HRESULT, PCWSTR};

/// Recycle rather than delete, ask nothing, take nothing along that was not named, and stop
/// at the first failure.
const FLAGS: u32 = FOFX_RECYCLEONDELETE
    | FOF_ALLOWUNDO
    | FOF_NO_UI
    | FOF_NO_CONNECTED_ELEMENTS
    | FOFX_EARLYFAILURE;

/// What the callbacks of one batch work with.
pub(crate) struct Shell {
    /// Reads the items and their bin. It keeps what the bin's records said, so the next
    /// batch gets the same one.
    pub disk: Rc<RefCell<WinFs>>,
    /// Called whenever something got further.
    pub moving: Box<dyn Fn()>,
    /// Whether to begin with another item.
    pub go_on: Box<dyn Fn() -> bool>,
    pub how: How,
}

/// Which of the guards stand. The tests take some away, on a volume made for that, to see
/// what Windows does without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum How {
    Guarded,
    /// Nothing is measured before Windows gets it.
    #[cfg(test)]
    Unmeasured,
    /// A saved page takes its folder along.
    #[cfg(test)]
    Connected,
}

impl How {
    fn flags(self) -> u32 {
        match self {
            #[cfg(test)]
            How::Connected => FLAGS & !FOF_NO_CONNECTED_ELEMENTS,
            _ => FLAGS,
        }
    }

    fn measures(self) -> bool {
        match self {
            #[cfg(test)]
            How::Unmeasured => false,
            _ => true,
        }
    }
}

/// Send the items to the bin as one operation, and say what became of each. The thread
/// must not have started COM.
pub(crate) fn recycle(items: &[Item], shell: Shell) -> Vec<Answer> {
    // Whatever goes wrong before Windows is asked, no item was touched.
    match Apartment::enter() {
        Ok(apartment) => perform(&apartment, items, Rc::new(shell)),
        Err(code) => vec![not_asked(code); items.len()],
    }
}

fn not_asked(code: HRESULT) -> Answer {
    without_place(State::NotAsked, code)
}

fn without_place(state: State, code: HRESULT) -> Answer {
    Answer {
        state,
        code,
        place: Vec::new(),
    }
}

/// A code that says that something did not happen.
fn failure(performed: HRESULT) -> HRESULT {
    if performed < 0 { performed } else { E_ABORT }
}

fn perform(apartment: &Apartment, items: &[Item], shell: Rc<Shell>) -> Vec<Answer> {
    let operation = match Operation::new(apartment).and_then(|operation| {
        let flags = shell.how.flags();
        operation.set_flags(flags).map(|()| operation)
    }) {
        Ok(operation) => operation,
        Err(code) => return vec![not_asked(code); items.len()],
    };
    // Read once for the batch, and less every item that goes.
    let room = Rc::new(Cell::new(None));
    let queued: Vec<Result<Sink, Answer>> = items
        .iter()
        .map(|item| {
            let shell_item = ShellItem::at(apartment, &item.path).map_err(not_asked)?;
            // The shell reads names its own way. What it found must be what was asked for.
            let named = shell_item
                .path()
                .filter(|found| is_name_of(found, &item.path))
                .ok_or_else(|| without_place(State::Misread, E_ABORT))?;
            #[cfg(test)]
            if !same_path(&named, &item.path) {
                println!("the shell calls it {}", String::from_utf16_lossy(&named));
            }
            let sink = Sink::new(Some(Target::new(item, named, &room)), &shell);
            // SAFETY: a live sink; the operation keeps a reference of its own.
            unsafe { operation.delete(&shell_item, sink.0) }.map_err(not_asked)?;
            Ok(sink)
        })
        .collect();
    let performed = if queued.iter().any(Result::is_ok) {
        // Without it a batch has the time it has, and no more.
        let watcher = Sink::new(None, &shell);
        // SAFETY: a live sink; the operation keeps a reference of its own.
        let advised = unsafe { operation.advise(watcher.0) };
        let performed = operation.perform();
        if let Ok(number) = advised {
            operation.unadvise(number);
        }
        performed
    } else {
        S_OK
    };
    let ended_early = performed < 0 || operation.any_aborted();
    queued
        .into_iter()
        .map(|sink| match sink {
            Ok(sink) => sink.seen().answer(performed, ended_early),
            Err(answer) => answer,
        })
        .collect()
}

/// Whether `found`, which the shell says, names the entry at `path`, whose names are the
/// disk's own.
fn is_name_of(found: &[u16], path: &[u16]) -> bool {
    same_path(found, path)
        || open_query_handle(&path_from(found))
            .map(HandleGuard)
            .and_then(|handle| final_path_of(handle.0))
            .is_ok_and(|real| same_path(&real.as_os_str().encode_wide().collect::<Vec<_>>(), path))
}

fn path_from(units: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(units))
}

/// The item of one sink.
struct Target {
    item: Item,
    /// What the shell calls it. Once it is gone, nobody can look that up any more.
    named: Vec<u16>,
    /// What is left in the bin, for the whole batch.
    room: Rc<Cell<Option<Room>>>,
    /// The file, held against writers from the last look until Windows is done with it.
    held: RefCell<Option<File>>,
}

impl Target {
    fn new(item: &Item, named: Vec<u16>, room: &Rc<Cell<Option<Room>>>) -> Target {
        Target {
            item: item.clone(),
            named,
            room: Rc::clone(room),
            held: RefCell::new(None),
        }
    }

    fn is(&self, found: &[u16]) -> bool {
        same_path(found, &self.item.path) || same_path(found, &self.named)
    }

    /// The last look: it has to be the file that was asked for, and it has to fit.
    fn may_go(&self, shell: &Shell) -> Result<(), State> {
        let path = path_from(&self.item.path);
        let wanted = FileIdentity {
            volume: VolumeId(self.item.volume),
            file: self.item.file,
        };
        let disk = &mut *shell.disk.borrow_mut();
        let still = |disk: &mut WinFs| match disk.stat(&path) {
            Ok(info) if info.identity == Some(wanted) => Ok(info),
            Ok(_) => Err(State::Exchanged),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(State::Exchanged),
            Err(_) => Err(State::Unchecked),
        };
        let mut info = still(disk)?;
        if !shell.how.measures() {
            return Ok(());
        }
        let refused = |why| match why {
            NotRecyclable::TooLarge { .. } | NotRecyclable::NoRoom { .. } => State::NoRoom,
            NotRecyclable::BinOff | NotRecyclable::NoBin => State::WouldBePermanent,
            _ => State::Unchecked,
        };
        // Before it is opened: nothing here may make a cloud service fetch a file.
        if let Some(why) = unfit(&info) {
            return Err(refused(why));
        }
        // What goes on in a folder nobody can hold off. The margin in the room is for that.
        if !info.is_dir() {
            let held = hold(&path)?;
            if identity_of_handle(held.as_raw_handle()) != Some(wanted) {
                return Err(State::Exchanged);
            }
            *self.held.borrow_mut() = Some(held);
            info = still(disk)?;
        }
        let mut room = match self.room.get() {
            Some(room) => room,
            None => Room::of(disk, &path, wanted.volume).map_err(refused)?,
        };
        let mut moving = || (shell.moving)();
        let taken = room.take(disk, &path, &info, Measure::WithStreams, &mut moving);
        self.room.set(Some(room));
        taken.map(|_| ()).map_err(refused)
    }
}

/// Open a file so that it can be moved and read, and not written to. That fails while
/// somebody has it open for writing.
fn hold(path: &Path) -> Result<File, State> {
    std::fs::OpenOptions::new()
        .access_mode(GENERIC_READ)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(code) if code == ERROR_SHARING_VIOLATION as i32 => State::InUse,
            _ => State::Unchecked,
        })
}

/// What Windows told one item's sink.
#[derive(Clone, Debug, Default)]
struct Seen {
    /// Something was stopped, with why.
    stopped: Option<State>,
    /// Windows was let at the item.
    let_at_it: bool,
    /// The result for the item, and its path in the bin if there is one.
    done: Option<(HRESULT, Option<Vec<u16>>)>,
    /// A result came for something else.
    strayed: bool,
}

impl Seen {
    fn answer(self, performed: HRESULT, ended_early: bool) -> Answer {
        let unclear = |code| without_place(State::Unclear, code);
        match (self.done, self.stopped) {
            _ if self.strayed => unclear(performed),
            (Some((code, Some(place))), _) if code >= 0 => Answer {
                state: State::Recycled,
                code,
                place,
            },
            // Done, it says, and nothing in the bin: deleted for good, or left alone.
            (Some((code, _)), None) if code >= 0 => unclear(code),
            (Some((code, _)), Some(State::NotReached)) if code >= 0 => {
                without_place(State::Interrupted, code)
            }
            (Some((code, _)), Some(state)) => without_place(state, code),
            (None, Some(state)) => without_place(state, failure(performed)),
            (Some((code, _)), None) => without_place(State::Failed, code),
            // Never heard of, although nothing stopped the batch.
            (None, None) if !ended_early => unclear(performed),
            // Another item's failure came first.
            (None, None) if self.let_at_it => without_place(State::Interrupted, performed),
            (None, None) => without_place(State::NotReached, failure(performed)),
        }
    }
}

/// The COM object behind an item's callbacks, or behind those of the whole operation when it
/// has no item: that one only hears how far things are. Windows calls it on the thread that
/// performs the operation, and on no other.
#[repr(C)]
struct SinkObject {
    table: *const ProgressSinkTable,
    references: Cell<u32>,
    target: Option<Target>,
    seen: RefCell<Seen>,
    shell: Rc<Shell>,
    /// What Windows last said it had done, and of how much.
    progress: Cell<(u32, u32)>,
}

/// Our own reference to a [`SinkObject`].
struct Sink(Raw);

impl Sink {
    fn new(target: Option<Target>, shell: &Rc<Shell>) -> Sink {
        let object = Box::new(SinkObject {
            table: &TABLE,
            references: Cell::new(1),
            target,
            seen: RefCell::default(),
            shell: Rc::clone(shell),
            progress: Cell::default(),
        });
        Sink(Box::into_raw(object).cast())
    }

    fn seen(&self) -> Seen {
        // SAFETY: our reference keeps the object alive.
        unsafe { object(self.0) }.seen.borrow().clone()
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // SAFETY: our own reference, given back once.
        unsafe { release(self.0) };
    }
}

/// # Safety
/// `this` has to be a live [`SinkObject`], which is what COM passes to its calls.
unsafe fn object<'a>(this: Raw) -> &'a SinkObject {
    // SAFETY: as above. Everything that changes in it is in a cell.
    unsafe { &*this.cast::<SinkObject>() }
}

unsafe extern "system" fn query_interface(
    this: Raw,
    interface: *const GUID,
    out: *mut Raw,
) -> HRESULT {
    if out.is_null() || interface.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked above; both are the caller's and valid by COM's rules.
    unsafe {
        let same = |known: &GUID| {
            let asked = &*interface;
            (asked.data1, asked.data2, asked.data3, asked.data4)
                == (known.data1, known.data2, known.data3, known.data4)
        };
        if same(&IID_IUNKNOWN) || same(&IID_IFILE_OPERATION_PROGRESS_SINK) {
            add_ref(this);
            *out = this;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref(this: Raw) -> u32 {
    // SAFETY: COM calls this on a live object.
    let references = &unsafe { object(this) }.references;
    references.set(references.get() + 1);
    references.get()
}

unsafe extern "system" fn release(this: Raw) -> u32 {
    // SAFETY: COM calls this on a live object.
    let references = &unsafe { object(this) }.references;
    let left = references.get() - 1;
    references.set(left);
    if left == 0 {
        // SAFETY: made by `Box::into_raw` in `Sink::new`, and that was the last reference.
        drop(unsafe { Box::from_raw(this.cast::<SinkObject>()) });
    }
    left
}

/// The last moment before Windows acts on an item. Only an error stops it.
unsafe extern "system" fn pre_delete_item(this: Raw, flags: u32, item: Raw) -> HRESULT {
    // SAFETY: COM passes a live object and a live item.
    let (sink, path) = unsafe { (object(this), path_of(item)) };
    let Some(target) = &sink.target else {
        return S_OK;
    };
    let stop = if !path.is_some_and(|path| target.is(&path)) {
        Some(State::Strayed)
    } else if !(sink.shell.go_on)() {
        Some(State::NotReached)
    } else if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE as u32 == 0 {
        Some(State::WouldBePermanent)
    } else {
        // Measuring a large folder takes its time, and a cancel may have come meanwhile.
        let last = || (!(sink.shell.go_on)()).then_some(State::NotReached);
        target.may_go(&sink.shell).err().or_else(last)
    };
    let mut seen = sink.seen.borrow_mut();
    match stop {
        Some(why) => {
            target.held.take();
            seen.stopped.get_or_insert(why);
            E_ABORT
        }
        None => {
            seen.let_at_it = true;
            S_OK
        }
    }
}

unsafe extern "system" fn post_delete_item(
    this: Raw,
    _flags: u32,
    item: Raw,
    result: HRESULT,
    new_item: Raw,
) -> HRESULT {
    // SAFETY: COM passes a live object, and items that are live or null.
    let (sink, path, place) = unsafe { (object(this), path_of(item), path_of(new_item)) };
    let Some(target) = &sink.target else {
        return S_OK;
    };
    let ours = path.is_none_or(|path| target.is(&path));
    if ours {
        target.held.take();
    }
    // It went, and not into the bin; or something went that nobody asked for. An error from
    // here ends the operation before it gets to the next item.
    let went_wrong = result >= 0 && (!ours || place.is_none());
    let mut seen = sink.seen.borrow_mut();
    if ours && seen.done.is_none() {
        seen.done = Some((result, place));
    } else if result >= 0 {
        seen.strayed = true;
    }
    if went_wrong { E_ABORT } else { S_OK }
}

/// Only a change counts: a call that repeats itself is no sign that anything moves.
unsafe extern "system" fn update_progress(this: Raw, total: u32, done: u32) -> HRESULT {
    // SAFETY: COM passes a live object.
    let sink = unsafe { object(this) };
    if sink.progress.replace((total, done)) != (total, done) {
        (sink.shell.moving)();
    }
    S_OK
}

static TABLE: ProgressSinkTable = ProgressSinkTable {
    unknown: UnknownTable {
        query_interface,
        add_ref,
        release,
    },
    start_operations: nothing,
    finish_operations: nothing_finished,
    pre_rename_item: nothing_named,
    post_rename_item: nothing_renamed,
    pre_move_item: nothing_placed,
    post_move_item: nothing_moved,
    pre_copy_item: nothing_placed,
    post_copy_item: nothing_moved,
    pre_delete_item,
    post_delete_item,
    pre_new_item: nothing_named,
    post_new_item: nothing_made,
    update_progress,
    reset_timer: nothing,
    pause_timer: nothing,
    resume_timer: nothing,
};

// The callbacks with nothing to say.
unsafe extern "system" fn nothing(_: Raw) -> HRESULT {
    S_OK
}
unsafe extern "system" fn nothing_finished(_: Raw, _: HRESULT) -> HRESULT {
    S_OK
}
unsafe extern "system" fn nothing_named(_: Raw, _: u32, _: Raw, _: PCWSTR) -> HRESULT {
    S_OK
}
unsafe extern "system" fn nothing_renamed(
    _: Raw,
    _: u32,
    _: Raw,
    _: PCWSTR,
    _: HRESULT,
    _: Raw,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn nothing_placed(_: Raw, _: u32, _: Raw, _: Raw, _: PCWSTR) -> HRESULT {
    S_OK
}
unsafe extern "system" fn nothing_moved(
    _: Raw,
    _: u32,
    _: Raw,
    _: Raw,
    _: PCWSTR,
    _: HRESULT,
    _: Raw,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn nothing_made(
    _: Raw,
    _: u32,
    _: Raw,
    _: PCWSTR,
    _: PCWSTR,
    _: u32,
    _: HRESULT,
    _: Raw,
) -> HRESULT {
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an item's sink makes of the callbacks it can get, with no shell involved.
    #[test]
    fn only_a_success_with_a_place_in_the_bin_counts() {
        let place = vec![1u16, 2];
        let state = |seen: Seen, performed, early| seen.answer(performed, early).state;
        let done = |code, place: Option<&Vec<u16>>| Seen {
            done: Some((code, place.cloned())),
            ..Seen::default()
        };
        assert_eq!(
            state(done(0x0027_0008, Some(&place)), S_OK, false),
            State::Recycled
        );
        assert_eq!(state(done(S_OK, None), S_OK, false), State::Unclear);
        assert_eq!(state(done(E_ABORT, None), S_OK, true), State::Failed);
        assert_eq!(
            state(done(E_ABORT, Some(&place)), S_OK, true),
            State::Failed
        );
        let stopped = Seen {
            stopped: Some(State::WouldBePermanent),
            ..Seen::default()
        };
        assert_eq!(
            state(stopped.clone(), E_ABORT, true),
            State::WouldBePermanent
        );
        // Whoever reads this has to see that Windows never acted on it.
        for performed in [S_OK, E_ABORT, -1] {
            assert!(stopped.clone().answer(performed, true).code < 0);
        }
        let cancelled = Seen {
            stopped: Some(State::NotReached),
            ..done(S_OK, None)
        };
        assert_eq!(state(cancelled, S_OK, true), State::Interrupted);
        // Stopped, and reported as done all the same, without a place.
        let both = Seen {
            done: Some((S_OK, None)),
            ..stopped
        };
        assert_eq!(state(both.clone(), S_OK, true), State::WouldBePermanent);
        assert_eq!(both.answer(S_OK, true).code, S_OK);
        assert_eq!(state(Seen::default(), S_OK, true), State::NotReached);
        let let_at_it = Seen {
            let_at_it: true,
            ..Seen::default()
        };
        assert_eq!(state(let_at_it, E_ABORT, true), State::Interrupted);
        assert_eq!(state(Seen::default(), S_OK, false), State::Unclear);
        let strayed = Seen {
            strayed: true,
            ..done(S_OK, Some(&place))
        };
        assert_eq!(state(strayed, S_OK, false), State::Unclear);
    }

    #[test]
    fn the_sink_counts_its_references_and_knows_its_interfaces() {
        let sink = Sink::new(Some(nothing_real()), &shell(|| {}));
        let mut out = std::ptr::null_mut();
        // SAFETY: the sink is live, and each reference taken here is given back.
        unsafe {
            for interface in [IID_IUNKNOWN, IID_IFILE_OPERATION_PROGRESS_SINK] {
                assert_eq!(query_interface(sink.0, &interface, &mut out), S_OK);
                assert_eq!(out, sink.0);
                assert_eq!(release(out), 1);
            }
            let other = GUID::from_u128(7);
            assert_eq!(query_interface(sink.0, &other, &mut out), E_NOINTERFACE);
            assert!(out.is_null());
            // An item that nobody can name is not the one that was asked for.
            assert_eq!(pre_delete_item(sink.0, 0x80, std::ptr::null_mut()), E_ABORT);
        }
        assert_eq!(sink.seen().stopped, Some(State::Strayed));
    }

    fn nothing_real() -> Target {
        let item = Item {
            path: Vec::new(),
            volume: 0,
            file: 0,
        };
        Target::new(&item, Vec::new(), &Rc::default())
    }

    fn shell(moving: impl Fn() + 'static) -> Rc<Shell> {
        Rc::new(Shell {
            disk: Rc::new(RefCell::new(WinFs::new())),
            moving: Box::new(moving),
            go_on: Box::new(|| true),
            how: How::Guarded,
        })
    }

    /// Success with nothing in the bin was a delete for good. The next item must not follow.
    #[test]
    fn a_delete_that_leaves_nothing_in_the_bin_ends_the_operation() {
        let null = std::ptr::null_mut();
        for (result, answer) in [
            (S_OK, E_ABORT),
            // What Windows says when it left the item out, which is no failure to it.
            (0x0027_000B, E_ABORT),
            (E_ABORT, S_OK),
        ] {
            let sink = Sink::new(Some(nothing_real()), &shell(|| {}));
            // SAFETY: a live sink, and no items.
            let returned = unsafe { post_delete_item(sink.0, 0x80, null, result, null) };
            assert_eq!(returned, answer, "{result:#x}");
            assert_eq!(sink.seen().done, Some((result, None)));
        }
        // A second result for one item is one for something else.
        let sink = Sink::new(Some(nothing_real()), &shell(|| {}));
        // SAFETY: as above.
        unsafe {
            assert_eq!(post_delete_item(sink.0, 0, null, E_ABORT, null), S_OK);
            assert_eq!(post_delete_item(sink.0, 0, null, S_OK, null), E_ABORT);
        }
        assert!(sink.seen().strayed);
    }

    #[test]
    fn only_progress_that_moves_is_passed_on() {
        let count = Rc::new(Cell::new(0));
        let counter = Rc::clone(&count);
        let sink = Sink::new(None, &shell(move || counter.set(counter.get() + 1)));
        let null = std::ptr::null_mut();
        // SAFETY: a live sink, and no items.
        unsafe {
            for (total, done) in [(10, 1), (10, 1), (10, 2), (20, 2), (20, 2)] {
                assert_eq!(update_progress(sink.0, total, done), S_OK);
            }
            // It has no say in what happens to any item.
            assert_eq!(pre_delete_item(sink.0, 0, null), S_OK);
            assert_eq!(post_delete_item(sink.0, 0, null, S_OK, null), S_OK);
        }
        assert_eq!(count.get(), 3);
    }
}
