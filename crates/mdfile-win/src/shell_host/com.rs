//! The three COM interfaces that recycling needs, declared by hand: `windows-sys` has
//! none, and the `windows` crate is not worth its size here. Layouts, order and
//! identifiers are those of `shobjidl_core.h`, checked against the `windows` crate 0.62.2.

use std::ffi::c_void;
use std::ptr::NonNull;
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::UI::Shell::{
    FileOperation, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

pub const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_IFILE_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
pub const IID_IFILE_OPERATION_PROGRESS_SINK: GUID =
    GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

/// An interface pointer, as the calls take it.
pub type Raw = *mut c_void;

#[repr(C)]
pub struct UnknownTable {
    pub query_interface: unsafe extern "system" fn(Raw, *const GUID, *mut Raw) -> HRESULT,
    pub add_ref: unsafe extern "system" fn(Raw) -> u32,
    pub release: unsafe extern "system" fn(Raw) -> u32,
}

/// `IFileOperation`. The calls nobody makes here are only places in the table.
#[repr(C)]
struct FileOperationTable {
    unknown: UnknownTable,
    advise: unsafe extern "system" fn(Raw, Raw, *mut u32) -> HRESULT,
    unadvise: unsafe extern "system" fn(Raw, u32) -> HRESULT,
    set_operation_flags: unsafe extern "system" fn(Raw, u32) -> HRESULT,
    set_progress_message: usize,
    set_progress_dialog: usize,
    set_properties: usize,
    set_owner_window: usize,
    apply_properties_to_item: usize,
    apply_properties_to_items: usize,
    rename_item: usize,
    rename_items: usize,
    move_item: usize,
    move_items: usize,
    copy_item: usize,
    copy_items: usize,
    delete_item: unsafe extern "system" fn(Raw, Raw, Raw) -> HRESULT,
    delete_items: usize,
    new_item: usize,
    perform_operations: unsafe extern "system" fn(Raw) -> HRESULT,
    get_any_operations_aborted: unsafe extern "system" fn(Raw, *mut i32) -> HRESULT,
}

/// `IShellItem`.
#[repr(C)]
struct ShellItemTable {
    unknown: UnknownTable,
    bind_to_handler: usize,
    get_parent: usize,
    get_display_name: unsafe extern "system" fn(Raw, i32, *mut PWSTR) -> HRESULT,
    get_attributes: usize,
    compare: usize,
}

/// `IFileOperationProgressSink`, which this program implements.
#[repr(C)]
pub struct ProgressSinkTable {
    pub unknown: UnknownTable,
    pub start_operations: unsafe extern "system" fn(Raw) -> HRESULT,
    pub finish_operations: unsafe extern "system" fn(Raw, HRESULT) -> HRESULT,
    pub pre_rename_item: unsafe extern "system" fn(Raw, u32, Raw, PCWSTR) -> HRESULT,
    pub post_rename_item: unsafe extern "system" fn(Raw, u32, Raw, PCWSTR, HRESULT, Raw) -> HRESULT,
    pub pre_move_item: unsafe extern "system" fn(Raw, u32, Raw, Raw, PCWSTR) -> HRESULT,
    pub post_move_item:
        unsafe extern "system" fn(Raw, u32, Raw, Raw, PCWSTR, HRESULT, Raw) -> HRESULT,
    pub pre_copy_item: unsafe extern "system" fn(Raw, u32, Raw, Raw, PCWSTR) -> HRESULT,
    pub post_copy_item:
        unsafe extern "system" fn(Raw, u32, Raw, Raw, PCWSTR, HRESULT, Raw) -> HRESULT,
    pub pre_delete_item: unsafe extern "system" fn(Raw, u32, Raw) -> HRESULT,
    pub post_delete_item: unsafe extern "system" fn(Raw, u32, Raw, HRESULT, Raw) -> HRESULT,
    pub pre_new_item: unsafe extern "system" fn(Raw, u32, Raw, PCWSTR) -> HRESULT,
    pub post_new_item:
        unsafe extern "system" fn(Raw, u32, Raw, PCWSTR, PCWSTR, u32, HRESULT, Raw) -> HRESULT,
    pub update_progress: unsafe extern "system" fn(Raw, u32, u32) -> HRESULT,
    pub reset_timer: unsafe extern "system" fn(Raw) -> HRESULT,
    pub pause_timer: unsafe extern "system" fn(Raw) -> HRESULT,
    pub resume_timer: unsafe extern "system" fn(Raw) -> HRESULT,
}

/// COM on this thread, in an apartment of its own, until this goes away. Everything made
/// in it has to go first. Neither can move to another thread.
pub struct Apartment(std::marker::PhantomData<*const ()>);

impl Apartment {
    pub fn enter() -> Result<Apartment, HRESULT> {
        let how = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: no pointers but the reserved null; undone on drop when it succeeded.
        let result = unsafe { CoInitializeEx(std::ptr::null(), how) };
        check(result).map(|()| Apartment(std::marker::PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful call in `enter`, on the same thread.
        unsafe { CoUninitialize() };
    }
}

pub fn check(result: HRESULT) -> Result<(), HRESULT> {
    if result < 0 { Err(result) } else { Ok(()) }
}

/// One reference to a COM object, given back on drop.
struct Owned(NonNull<c_void>);

impl Owned {
    /// Take over the reference a call has put into `out`.
    fn from_call(result: HRESULT, out: Raw) -> Result<Owned, HRESULT> {
        const E_POINTER: HRESULT = 0x8000_4003_u32 as HRESULT;
        check(result)?;
        NonNull::new(out).map(Owned).ok_or(E_POINTER)
    }

    /// The object's table of calls.
    ///
    /// # Safety
    /// The object has to be of the interface that `T` describes.
    unsafe fn table<T>(&self) -> &T {
        // SAFETY: a COM object starts with the pointer to its table, which outlives it.
        unsafe { &**self.0.as_ptr().cast::<*const T>() }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: every interface starts with IUnknown, and this reference is ours.
        unsafe { (self.table::<UnknownTable>().release)(self.0.as_ptr()) };
    }
}

/// Windows' own object for file operations.
pub struct Operation(Owned);

impl Operation {
    pub fn new(_: &Apartment) -> Result<Operation, HRESULT> {
        let mut out = std::ptr::null_mut();
        // SAFETY: valid identifiers and a valid place for the pointer.
        let result = unsafe {
            CoCreateInstance(
                &FileOperation,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILE_OPERATION,
                &mut out,
            )
        };
        Owned::from_call(result, out).map(Operation)
    }

    fn table(&self) -> &FileOperationTable {
        // SAFETY: made as an IFileOperation above.
        unsafe { self.0.table() }
    }

    pub fn set_flags(&self, flags: u32) -> Result<(), HRESULT> {
        // SAFETY: a live object and its own call.
        check(unsafe { (self.table().set_operation_flags)(self.0.0.as_ptr(), flags) })
    }

    /// Have `sink` hear of the whole operation. The number is for [`Self::unadvise`].
    ///
    /// # Safety
    /// As for [`Self::delete`].
    pub unsafe fn advise(&self, sink: Raw) -> Result<u32, HRESULT> {
        let mut number = 0;
        // SAFETY: live objects, the caller vouches for the sink, and a valid place.
        check(unsafe { (self.table().advise)(self.0.0.as_ptr(), sink, &mut number) })?;
        Ok(number)
    }

    pub fn unadvise(&self, number: u32) {
        // SAFETY: a live object and its own call; it refuses a number it did not give.
        unsafe { (self.table().unadvise)(self.0.0.as_ptr(), number) };
    }

    /// Queue the deletion of `item`, with callbacks for it alone.
    ///
    /// # Safety
    /// `sink` has to be a live `IFileOperationProgressSink`. The operation takes a
    /// reference of its own.
    pub unsafe fn delete(&self, item: &ShellItem, sink: Raw) -> Result<(), HRESULT> {
        // SAFETY: live objects; the caller vouches for the sink.
        check(unsafe { (self.table().delete_item)(self.0.0.as_ptr(), item.0.0.as_ptr(), sink) })
    }

    pub fn perform(&self) -> HRESULT {
        // SAFETY: a live object and its own call.
        unsafe { (self.table().perform_operations)(self.0.0.as_ptr()) }
    }

    /// Whether Windows says that anything was left undone. No answer counts as yes.
    pub fn any_aborted(&self) -> bool {
        let mut aborted = 1;
        // SAFETY: a live object and a valid place for the answer.
        let result =
            unsafe { (self.table().get_any_operations_aborted)(self.0.0.as_ptr(), &mut aborted) };
        result < 0 || aborted != 0
    }
}

pub struct ShellItem(Owned);

impl ShellItem {
    /// The shell's item for a path, given without its terminator.
    pub fn at(_: &Apartment, path: &[u16]) -> Result<ShellItem, HRESULT> {
        let mut name = path.to_vec();
        name.push(0);
        let mut out = std::ptr::null_mut();
        // SAFETY: a terminated name that outlives the call and a valid place for the pointer.
        let result = unsafe {
            SHCreateItemFromParsingName(
                name.as_ptr(),
                std::ptr::null_mut(),
                &IID_ISHELL_ITEM,
                &mut out,
            )
        };
        Owned::from_call(result, out).map(ShellItem)
    }

    pub fn path(&self) -> Option<Vec<u16>> {
        // SAFETY: a live IShellItem.
        unsafe { path_of(self.0.0.as_ptr()) }
    }
}

/// The file system path of an item that a callback was given.
///
/// # Safety
/// `item` has to be null or a live `IShellItem`.
pub unsafe fn path_of(item: Raw) -> Option<Vec<u16>> {
    if item.is_null() {
        return None;
    }
    let mut text: PWSTR = std::ptr::null_mut();
    // SAFETY: a live IShellItem and a valid place for the text.
    let result = unsafe {
        let table = &**item.cast::<*const ShellItemTable>();
        (table.get_display_name)(item, SIGDN_FILESYSPATH, &mut text)
    };
    if result < 0 || text.is_null() {
        return None;
    }
    // SAFETY: the text is Windows' own, ends with a zero, and is given back once copied.
    unsafe {
        let length = (0..).take_while(|at| *text.add(*at) != 0).count();
        let copy = std::slice::from_raw_parts(text, length).to_vec();
        CoTaskMemFree(text.cast());
        Some(copy)
    }
}
