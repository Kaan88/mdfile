//! The real clipboard. Everything here runs on the clipboard worker.

use super::{Backend, Bell, Content, Taken, hdrop};
use mdfile_core::clipboard::Effect;
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::{
            CLIPBRD_E_CANT_OPEN, CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, S_OK,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar},
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
                GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{
                CF_HDROP, CF_UNICODETEXT, OleGetClipboard, OleInitialize, OleUninitialize,
                ReleaseStgMedium,
            },
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
            WM_CLIPBOARDUPDATE,
        },
    },
    core::{GUID, HRESULT, w},
};

/// Another program normally has the clipboard open for a few milliseconds.
const TRIES: u32 = 25;
const PAUSE: Duration = Duration::from_millis(20);

const EFFECT_NONE: u32 = 0;
const EFFECT_MOVE: u32 = 2;

// SAFETY: an event handle may be used from any thread. `Bell` closes it once, on drop.
unsafe impl Send for Bell {}
// SAFETY: as above.
unsafe impl Sync for Bell {}

impl Bell {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name; the result is checked.
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { event })
    }

    pub fn ring(&self) {
        // SAFETY: the event lives as long as `self`.
        unsafe { SetEvent(self.event) };
    }

    pub fn wait(&self, limit: Option<Duration>) {
        // SAFETY: the event lives as long as `self`.
        unsafe { WaitForSingleObject(self.event, millis(limit)) };
    }
}

fn millis(limit: Option<Duration>) -> u32 {
    limit.map_or(INFINITE, |limit| {
        u32::try_from(limit.as_millis()).map_or(INFINITE - 1, |ms| ms.min(INFINITE - 1))
    })
}

impl Drop for Bell {
    fn drop(&mut self) {
        // SAFETY: created by `new`, closed only here.
        unsafe { CloseHandle(self.event) };
    }
}

/// A window that is never shown and gets no broadcasts. Belongs to the thread that made it.
struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> io::Result<Self> {
        // SAFETY: `STATIC` is a system class; every pointer is null or a literal.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(window))
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // SAFETY: made by this thread and destroyed once.
        unsafe { DestroyWindow(self.0) };
    }
}

fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        "another program is using the clipboard",
    )
}

/// The open clipboard. Kept for as few calls as possible: nobody else can use it meanwhile.
struct Open;

impl Open {
    fn new(owner: HWND) -> io::Result<Self> {
        for attempt in 0..TRIES {
            if attempt > 0 {
                std::thread::sleep(PAUSE);
            }
            // SAFETY: `owner` is a live window of this thread.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Self);
            }
        }
        Err(busy())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: opened by this thread in `new`.
        unsafe { CloseClipboard() };
    }
}

/// Moveable global memory, as the clipboard wants it. Freed unless handed over.
struct Global(HGLOBAL);

impl Global {
    fn new(bytes: &[u8]) -> io::Result<Self> {
        // SAFETY: the block is checked, locked, filled within its size and unlocked.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if block.is_null() {
                return Err(io::Error::last_os_error());
            }
            let block = Self(block);
            let to = GlobalLock(block.0);
            if to.is_null() {
                return Err(io::Error::last_os_error());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
            GlobalUnlock(block.0);
            Ok(block)
        }
    }

    fn hand_over(self) {
        std::mem::forget(self);
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        // SAFETY: still ours, so nobody else frees it.
        unsafe { GlobalFree(self.0) };
    }
}

/// Copy a block that belongs to someone else.
///
/// # Safety
/// `block` must be a global memory handle that stays valid during the call.
unsafe fn copy_block(block: HGLOBAL) -> io::Result<Vec<u8>> {
    // SAFETY: the caller vouches for the handle. The size is the allocator's own, and the
    // block stays locked while it is copied.
    unsafe {
        let size = GlobalSize(block);
        if size > hdrop::MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the clipboard's content is too large",
            ));
        }
        let from = GlobalLock(block);
        if from.is_null() {
            return Err(io::Error::last_os_error());
        }
        let bytes = std::slice::from_raw_parts(from.cast::<u8>(), size).to_vec();
        GlobalUnlock(block);
        Ok(bytes)
    }
}

/// The part of `IDataObject` that is used here, in the order of the interface.
#[repr(C)]
struct DataObjectTable {
    query_interface: unsafe extern "system" fn(
        *mut DataObject,
        *const GUID,
        *mut *mut core::ffi::c_void,
    ) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut DataObject) -> u32,
    release: unsafe extern "system" fn(*mut DataObject) -> u32,
    get_data:
        unsafe extern "system" fn(*mut DataObject, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
    get_data_here:
        unsafe extern "system" fn(*mut DataObject, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
    query_get_data: unsafe extern "system" fn(*mut DataObject, *const FORMATETC) -> HRESULT,
    get_canonical_format:
        unsafe extern "system" fn(*mut DataObject, *const FORMATETC, *mut FORMATETC) -> HRESULT,
    set_data: unsafe extern "system" fn(
        *mut DataObject,
        *const FORMATETC,
        *const STGMEDIUM,
        i32,
    ) -> HRESULT,
}

#[repr(C)]
pub struct DataObject {
    table: *const DataObjectTable,
}

/// One reference to a data object, used and released on the thread that got it.
pub struct Object(*mut DataObject);

fn format_of(format: u32) -> FORMATETC {
    FORMATETC {
        // Registered formats are 0xC000..=0xFFFF.
        cfFormat: format as u16,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    }
}

fn retried(mut call: impl FnMut() -> HRESULT) -> io::Result<()> {
    for attempt in 0..TRIES {
        if attempt > 0 {
            std::thread::sleep(PAUSE);
        }
        match call() {
            S_OK => return Ok(()),
            CLIPBRD_E_CANT_OPEN => {}
            error => return Err(io::Error::from_raw_os_error(error)),
        }
    }
    Err(busy())
}

impl Object {
    fn from_clipboard() -> io::Result<Self> {
        let mut object = null_mut();
        // SAFETY: OLE is initialized on this thread and the out-pointer is a local.
        retried(|| unsafe { OleGetClipboard(&mut object) })?;
        if object.is_null() {
            return Err(io::Error::other("the clipboard gave no data"));
        }
        Ok(Self(object.cast()))
    }

    fn read(&self, format: u32) -> io::Result<Option<Vec<u8>>> {
        let wanted = format_of(format);
        // SAFETY: a live object and its own table; every out-pointer is a local. A medium
        // that was filled is released exactly once, after its block was copied.
        unsafe {
            let table = &*(*self.0).table;
            if (table.query_get_data)(self.0, &wanted) != S_OK {
                return Ok(None);
            }
            let mut medium: STGMEDIUM = std::mem::zeroed();
            retried(|| (table.get_data)(self.0, &wanted, &mut medium))?;
            let bytes = if medium.tymed == TYMED_HGLOBAL as u32 && !medium.u.hGlobal.is_null() {
                copy_block(medium.u.hGlobal).map(Some)
            } else {
                Ok(None)
            };
            ReleaseStgMedium(&mut medium);
            bytes
        }
    }

    fn write(&self, format: u32, value: u32) -> io::Result<()> {
        let block = Global::new(&value.to_le_bytes())?;
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL as u32,
            u: STGMEDIUM_0 { hGlobal: block.0 },
            pUnkForRelease: null_mut(),
        };
        // SAFETY: a live object and its own table. The object owns the block once it accepts.
        let result =
            unsafe { ((*(*self.0).table).set_data)(self.0, &format_of(format), &medium, 1) };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        block.hand_over();
        Ok(())
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: this is the one reference that was given to us.
        unsafe { ((*(*self.0).table).release)(self.0) };
    }
}

pub enum Cut {
    /// Put there by this window, under this number.
    Ours(u32),
    Theirs {
        object: Object,
        sequence: u32,
    },
}

pub struct System {
    listener: MessageWindow,
    ole: bool,
    effect: u32,
    marker: u32,
    performed: u32,
    logical: u32,
    succeeded: u32,
    /// The number our last write went under; 0 before the first.
    writes: u32,
    /// The clipboard's own count right after our last write.
    sequence: u32,
}

fn sequence() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetClipboardSequenceNumber() }
}

fn available(format: u32) -> bool {
    // SAFETY: no pointers.
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

impl System {
    pub fn new() -> io::Result<Self> {
        let listener = MessageWindow::new()?;
        let register = |name| {
            // SAFETY: a literal, zero-terminated name.
            match unsafe { RegisterClipboardFormatW(name) } {
                0 => Err(io::Error::last_os_error()),
                format => Ok(format),
            }
        };
        let system = Self {
            effect: register(w!("Preferred DropEffect"))?,
            marker: register(w!("mdfile clipboard owner"))?,
            performed: register(w!("Performed DropEffect"))?,
            logical: register(w!("Logical Performed DropEffect"))?,
            succeeded: register(w!("Paste Succeeded"))?,
            listener,
            ole: false,
            writes: 0,
            sequence: 0,
        };
        // SAFETY: the window is alive; `drop` removes it again.
        if unsafe { AddClipboardFormatListener(system.listener.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(system)
    }

    /// Two windows of mdfile are two processes with the same marker format.
    fn token(&self, write: u32) -> [u8; 8] {
        (u64::from(std::process::id()) << 32 | u64::from(write)).to_le_bytes()
    }

    /// Whether the open clipboard carries this token.
    fn carries(&self, _open: &Open, write: u32) -> bool {
        // SAFETY: the clipboard is open, so the block stays valid while it is copied.
        unsafe {
            let block = GetClipboardData(self.marker);
            !block.is_null() && copy_block(block).is_ok_and(|b| b.starts_with(&self.token(write)))
        }
    }

    fn take_once(&mut self) -> io::Result<Option<(Taken<Cut>, u32)>> {
        let sequence = sequence();
        if !available(CF_HDROP as u32) {
            return Ok(None);
        }
        // Not to know would mean telling the wrong program, or none, about the move.
        let ours = self.ours().ok_or_else(busy)?.then_some(self.writes);
        let object = Object::from_clipboard()?;
        let effect = hdrop::effect_of(object.read(self.effect)?.as_deref());
        let Some(list) = object.read(CF_HDROP as u32)? else {
            return Ok(None);
        };
        let paths = hdrop::decode(&list, ansi)?;
        let cut = (effect == Effect::Move).then(|| match ours {
            Some(write) => Cut::Ours(write),
            None => Cut::Theirs { object, sequence },
        });
        Ok(Some((Taken { paths, effect, cut }, sequence)))
    }
}

/// Names from a program that still uses the ANSI code page.
fn ansi(name: &[u8]) -> Option<OsString> {
    let length = i32::try_from(name.len()).ok()?;
    // SAFETY: both lengths describe their own buffer; the first call only measures.
    unsafe {
        let flags = MB_ERR_INVALID_CHARS;
        let units = MultiByteToWideChar(CP_ACP, flags, name.as_ptr(), length, null_mut(), 0);
        let mut wide = vec![0; usize::try_from(units).ok().filter(|&n| n > 0)?];
        let done = MultiByteToWideChar(
            CP_ACP,
            flags,
            name.as_ptr(),
            length,
            wide.as_mut_ptr(),
            units,
        );
        (done == units).then(|| OsString::from_wide(&wide))
    }
}

impl Backend for System {
    type Cut = Cut;

    fn put(&mut self, content: Content<'_>) -> io::Result<()> {
        // Shared by the process, or two clipboards in it could take each other's mark for
        // their own.
        static WRITES: AtomicU32 = AtomicU32::new(1);
        let write = WRITES.fetch_add(1, Ordering::Relaxed);
        // The effect comes before the files: whoever sees the files can see what they are for.
        let blocks: Vec<(u32, Global)> = match content {
            Content::Files { paths, effect } => vec![
                (self.marker, Global::new(&self.token(write))?),
                (
                    self.effect,
                    Global::new(&hdrop::effect_bits(effect).to_le_bytes())?,
                ),
                (CF_HDROP as u32, Global::new(&hdrop::encode(paths)?)?),
            ],
            Content::Text(text) => {
                let units = text.encode_utf16().chain([0]);
                let bytes: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
                vec![(CF_UNICODETEXT as u32, Global::new(&bytes)?)]
            }
        };
        // An owner of its own, gone before this returns: an owning window is sent messages
        // by the next program that copies, and would keep it waiting while a list is built.
        // The data stays, since none of it is rendered late.
        let owner = MessageWindow::new()?;
        let open = Open::new(owner.0)?;
        // SAFETY: the clipboard is open and owned by `owner`. Each block belongs to the
        // system once `SetClipboardData` accepts it, and is freed by `Global` otherwise.
        unsafe {
            if EmptyClipboard() == 0 {
                return Err(io::Error::last_os_error());
            }
            for (format, block) in blocks {
                if SetClipboardData(format, block.0 as HANDLE).is_null() {
                    let error = io::Error::last_os_error();
                    // Files without their effect would turn a cut into something else.
                    EmptyClipboard();
                    return Err(error);
                }
                block.hand_over();
            }
        }
        self.writes = write;
        self.sequence = sequence();
        drop(open);
        Ok(())
    }

    fn ours(&mut self) -> Option<bool> {
        if self.sequence != 0 && sequence() == self.sequence {
            return Some(true);
        }
        // Closing the clipboard, or a clipboard tool that adds a note, also counts as a
        // change. Look for our own mark before giving up.
        if self.writes == 0 || !available(self.marker) {
            return Some(false);
        }
        let open = Open::new(self.listener.0).ok()?;
        let ours = self.carries(&open, self.writes);
        if ours {
            self.sequence = sequence();
        }
        Some(ours)
    }

    fn take(&mut self) -> io::Result<Option<Taken<Cut>>> {
        if !self.ole {
            // SAFETY: once on this thread, undone in `drop`.
            let result = unsafe { OleInitialize(null()) };
            if result < 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            self.ole = true;
        }
        // The files of one program with the effect of the next would be a wrong move. Data
        // that its program only now produces also counts as a change, so look again.
        for _ in 0..3 {
            match self.take_once() {
                Ok(Some((taken, seen))) if seen == sequence() => return Ok(Some(taken)),
                Ok(None) => return Ok(None),
                Ok(Some(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(busy())
    }

    fn moved(&mut self, cut: Cut) {
        match cut {
            Cut::Ours(write) => {
                if let Ok(open) = Open::new(self.listener.0)
                    && self.carries(&open, write)
                {
                    // SAFETY: open, and still our own content.
                    unsafe { EmptyClipboard() };
                }
            }
            Cut::Theirs {
                object,
                sequence: taken,
            } => {
                let untouched = sequence() == taken;
                // We moved the files, so there is nothing left for the source to delete:
                // performed "none", in effect "move", and the paste is complete.
                let told = object
                    .write(self.performed, EFFECT_NONE)
                    .and_then(|()| object.write(self.logical, EFFECT_MOVE))
                    .and_then(|()| object.write(self.succeeded, EFFECT_MOVE));
                // A source that takes no report still must not offer the cut a second time.
                let _ = told;
                if untouched
                    && let Ok(_open) = Open::new(self.listener.0)
                    && sequence() == taken
                {
                    // SAFETY: open, and still what was read.
                    unsafe { EmptyClipboard() };
                }
            }
        }
    }

    fn wait(&mut self, bell: &Bell, limit: Option<Duration>) {
        loop {
            // SAFETY: one live event handle; the message buffer is a local.
            unsafe {
                let woke = MsgWaitForMultipleObjectsEx(
                    1,
                    &bell.event,
                    millis(limit),
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if woke == WAIT_OBJECT_0 || woke == WAIT_TIMEOUT {
                    return;
                }
                if woke != WAIT_OBJECT_0 + 1 {
                    // Never spin on a failure that repeats.
                    std::thread::sleep(PAUSE);
                    return;
                }
                let mut message: MSG = std::mem::zeroed();
                let mut changed = false;
                while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    changed |= message.message == WM_CLIPBOARDUPDATE;
                    DispatchMessageW(&message);
                }
                if changed {
                    return;
                }
            }
        }
    }
}

impl Drop for System {
    fn drop(&mut self) {
        // SAFETY: both calls undo what this thread did, once.
        unsafe {
            RemoveClipboardFormatListener(self.listener.0);
            if self.ole {
                OleUninitialize();
            }
        }
    }
}
