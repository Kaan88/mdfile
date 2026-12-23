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
//! `PreDeleteItem` is where it says so in advance. That is a guard and no guarantee, so
//! `PostDeleteItem` ends the whole operation as soon as an item went and nothing came into
//! the bin: whatever did that must not get the next one.
//!
//! Windows also ties a saved web page to its folder of pictures and deletes the two
//! together. mdfile deletes what was selected and says what it deleted, so that is off.

use super::com::{
    Apartment, IID_IFILE_OPERATION_PROGRESS_SINK, IID_IUNKNOWN, Operation, ProgressSinkTable, Raw,
    ShellItem, UnknownTable, path_of,
};
use super::protocol::{Answer, Item, State};
use crate::bin_record::same_path;
use crate::ops::reads::{HandleGuard, identity_of_handle, open_query_handle};
use mdfile_core::ops::fs::{FileIdentity, VolumeId};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use windows_sys::Win32::Foundation::{E_ABORT, E_NOINTERFACE, E_POINTER, S_OK};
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

/// Send the items to the bin as one operation, and say what became of each. The thread
/// must not have started COM. `moving` is called whenever Windows says it got further.
pub(crate) fn recycle(items: &[Item], moving: Rc<dyn Fn()>) -> Vec<Answer> {
    // Whatever goes wrong before Windows is asked, no item was touched.
    match Apartment::enter() {
        Ok(apartment) => perform(&apartment, items, moving),
        Err(code) => vec![failed(code); items.len()],
    }
}

fn failed(code: HRESULT) -> Answer {
    Answer {
        state: State::Failed,
        code,
        place: Vec::new(),
    }
}

fn perform(apartment: &Apartment, items: &[Item], moving: Rc<dyn Fn()>) -> Vec<Answer> {
    let operation = match Operation::new(apartment)
        .and_then(|operation| operation.set_flags(FLAGS).map(|()| operation))
    {
        Ok(operation) => operation,
        Err(code) => return vec![failed(code); items.len()],
    };
    let queued: Vec<Result<Sink, HRESULT>> = items
        .iter()
        .map(|item| {
            let shell_item = ShellItem::at(apartment, &item.path)?;
            // The shell reads names its own way. What it found must be what was asked for.
            if !shell_item
                .path()
                .is_some_and(|found| same_path(&found, &item.path))
            {
                return Err(E_ABORT);
            }
            let sink = Sink::new(Some(item.clone()), None);
            // SAFETY: a live sink; the operation keeps a reference of its own.
            unsafe { operation.delete(&shell_item, sink.0)? };
            Ok(sink)
        })
        .collect();
    let performed = if queued.iter().any(Result::is_ok) {
        // Without it a batch has the time it has, and no more.
        let watcher = Sink::new(None, Some(moving));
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
            Err(code) => failed(code),
        })
        .collect()
}

/// What Windows told one item's sink.
#[derive(Clone, Debug, Default)]
struct Seen {
    /// Something was stopped, with why.
    stopped: Option<State>,
    /// The result for the item, and its path in the bin if there is one.
    done: Option<(HRESULT, Option<Vec<u16>>)>,
    /// A result came for something else.
    strayed: bool,
}

impl Seen {
    fn answer(self, performed: HRESULT, ended_early: bool) -> Answer {
        let unclear = |code| Answer {
            state: State::Unclear,
            code,
            place: Vec::new(),
        };
        match (self.done, self.stopped) {
            _ if self.strayed => unclear(performed),
            (Some((code, Some(place))), _) if code >= 0 => Answer {
                state: State::Recycled,
                code,
                place,
            },
            // Done, it says, and nothing in the bin: deleted for good, or left alone.
            (Some((code, _)), None) if code >= 0 => unclear(code),
            (done, Some(state)) => Answer {
                state,
                code: done.map_or(performed, |(code, _)| code),
                place: Vec::new(),
            },
            (Some((code, _)), None) => failed(code),
            // Never heard of, although nothing stopped the batch.
            (None, None) if !ended_early => unclear(performed),
            // Let through or not, another item's failure came first. The engine looks
            // before it sends one of these again.
            (None, None) => Answer {
                state: State::NotReached,
                code: performed,
                place: Vec::new(),
            },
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
    item: Option<Item>,
    seen: RefCell<Seen>,
    moving: Option<Rc<dyn Fn()>>,
    /// What Windows last said it had done, and of how much.
    progress: Cell<(u32, u32)>,
}

/// Our own reference to a [`SinkObject`].
struct Sink(Raw);

impl Sink {
    fn new(item: Option<Item>, moving: Option<Rc<dyn Fn()>>) -> Sink {
        let object = Box::new(SinkObject {
            table: &TABLE,
            references: Cell::new(1),
            item,
            seen: RefCell::default(),
            moving,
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
    let Some(wanted) = &sink.item else {
        return S_OK;
    };
    let ours = path.is_some_and(|path| same_path(&path, &wanted.path));
    let stop = if !ours {
        Some(State::Strayed)
    } else if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE as u32 == 0 {
        Some(State::WouldBePermanent)
    } else if !is_still(wanted) {
        Some(State::Exchanged)
    } else {
        None
    };
    let mut seen = sink.seen.borrow_mut();
    match stop {
        Some(why) => {
            seen.stopped.get_or_insert(why);
            E_ABORT
        }
        None => S_OK,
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
    let Some(wanted) = &sink.item else {
        return S_OK;
    };
    let ours = path.is_none_or(|path| same_path(&path, &wanted.path));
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
    if sink.progress.replace((total, done)) != (total, done)
        && let Some(moving) = &sink.moving
    {
        moving();
    }
    S_OK
}

/// Whether the file that was asked for still has its name.
fn is_still(item: &Item) -> bool {
    let path = PathBuf::from(OsString::from_wide(&item.path));
    let wanted = FileIdentity {
        volume: VolumeId(item.volume),
        file: item.file,
    };
    open_query_handle(&path)
        .map(HandleGuard)
        .is_ok_and(|handle| identity_of_handle(handle.0) == Some(wanted))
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
        // Stopped, and reported as done all the same, without a place.
        let both = Seen {
            done: Some((S_OK, None)),
            ..stopped
        };
        assert_eq!(state(both, S_OK, true), State::WouldBePermanent);
        assert_eq!(state(Seen::default(), S_OK, true), State::NotReached);
        assert_eq!(state(Seen::default(), S_OK, false), State::Unclear);
        let strayed = Seen {
            strayed: true,
            ..done(S_OK, Some(&place))
        };
        assert_eq!(state(strayed, S_OK, false), State::Unclear);
    }

    #[test]
    fn the_sink_counts_its_references_and_knows_its_interfaces() {
        let sink = Sink::new(Some(nothing_real()), None);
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

    fn nothing_real() -> Item {
        Item {
            path: Vec::new(),
            volume: 0,
            file: 0,
        }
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
            let sink = Sink::new(Some(nothing_real()), None);
            // SAFETY: a live sink, and no items.
            let returned = unsafe { post_delete_item(sink.0, 0x80, null, result, null) };
            assert_eq!(returned, answer, "{result:#x}");
            assert_eq!(sink.seen().done, Some((result, None)));
        }
        // A second result for one item is one for something else.
        let sink = Sink::new(Some(nothing_real()), None);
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
        let sink = Sink::new(None, Some(Rc::new(move || counter.set(counter.get() + 1))));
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
