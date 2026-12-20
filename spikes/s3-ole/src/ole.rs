//! The Windows side of spike S3: OLE on the UI thread, our own `IDropTarget` (with the pointer's
//! position), and a drag out with `DoDragDrop` of a `CF_HDROP` data object.
//!
//! Nothing here knows the toolkit. What it needs from it comes in as an `HWND`, a shared
//! [`View`] and [`Hooks`](crate::hooks::Hooks); what the host does not offer yet is in
//! `proposed.rs` and `hooks.rs`.
//!
//! API names and signatures are those of the `windows` crate 0.62.2.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use s3_logic::coords;
use s3_logic::drag::{Dirty, DropState};
use s3_logic::effect::{self, Keys};
use s3_logic::hdrop;
use s3_logic::rows::RowList;
use windows::Win32::Foundation::{
    DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_DVASPECT, DV_E_FORMATETC, DV_E_TYMED, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY,
    E_POINTER, E_UNEXPECTED, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, POINT, POINTL,
    RPC_E_CALL_REJECTED, RPC_E_CHANGED_MODE, S_OK,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl,
    OleUninitialize, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use windows::core::{BOOL, Error, HRESULT, Interface, Ref, Result, implement, w};

use crate::diagnostics::{catch, line};
use crate::files::RunFiles;
use crate::hooks::{Hooks, HoverPoint, highlight, trace};

// The generated wrappers convert successful HRESULTs into (), losing S_OK vs. S_FALSE.
mod raw {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::core::{HRESULT, link};

    link!("ole32.dll" "system" fn OleInitialize(reserved: *const c_void) -> HRESULT);
    link!("ole32.dll" "system" fn RegisterDragDrop(hwnd: HWND, target: *mut c_void) -> HRESULT);
    link!("ole32.dll" "system" fn RevokeDragDrop(hwnd: HWND) -> HRESULT);
}

/// What the drop target reads and writes, shared with the application's `draw`. All on the UI
/// thread (`Rc`, `RefCell`): no borrow may be held across a call into [`Hooks`].
pub struct View {
    pub drop: DropState,
    pub list: RowList,
}

pub type SharedView = Rc<RefCell<View>>;

fn format(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn com<T>(name: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch(name, f).unwrap_or_else(|| Err(Error::from(E_UNEXPECTED)))
}

fn com_hr(name: &str, f: impl FnOnce() -> HRESULT) -> HRESULT {
    com(name, || Ok(f())).unwrap_or_else(|e| e.code())
}

// ---------------------------------------------------------------------------------------------
// The drop target
// ---------------------------------------------------------------------------------------------

// Not agile: the target holds UI-thread-only `Rc` state, so COM must not hand it to another
// thread (the macro's default is agile).
#[implement(IDropTarget, Agile = false)]
struct Target {
    hwnd: HWND,
    view: SharedView,
    hooks: Rc<Hooks>,
    active: Cell<bool>,
    /// The effect with no key held (PLAN: move on the same volume, copy otherwise; the spike
    /// does not know the volume of a foreign drag, so the caller says).
    default: u32,
}

impl Target {
    /// OLE's screen point as logical px in the client area.
    fn point(&self, pt: &POINTL) -> Result<(f32, f32)> {
        let mut p = POINT { x: pt.x, y: pt.y };
        // SAFETY: the target belongs to this window and p is writable local memory.
        let (dpi, converted) = unsafe {
            (
                GetDpiForWindow(self.hwnd),
                ScreenToClient(self.hwnd, &mut p),
            )
        };
        if dpi == 0 || !converted.as_bool() {
            return Err(Error::from(E_FAIL));
        }
        Ok(coords::to_logical((p.x, p.y), f64::from(dpi) / 96.0))
    }

    fn callback<T>(&self, name: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        com(name, || {
            if self.active.replace(true) {
                trace(
                    self.hooks.t0,
                    format_args!("OLE {name}: nested target callback rejected"),
                );
                return Err(Error::from(RPC_E_CALL_REJECTED));
            }
            struct Reset<'a>(&'a Cell<bool>);
            impl Drop for Reset<'_> {
                fn drop(&mut self) {
                    self.0.set(false);
                }
            }
            let _reset = Reset(&self.active);
            f()
        })
    }

    /// OLE owns the in/out pointer. Do not keep an exclusive Rust reference live across a call
    /// into another COM object or a re-entrant message dispatch.
    unsafe fn effect_callback(
        &self,
        name: &str,
        pt: &POINTL,
        output: *mut DROPEFFECT,
        f: impl FnOnce(u32, (f32, f32)) -> Result<u32>,
    ) -> Result<()> {
        if output.is_null() {
            return Err(Error::from(E_POINTER));
        }
        // SAFETY: the caller supplies OLE's readable and writable effect pointer.
        let allowed = unsafe { output.replace(DROPEFFECT(effect::NONE)) }.0;
        self.callback(name, || {
            let at = match self.point(pt) {
                Ok(at) => at,
                Err(e) => {
                    self.clear_hover()?;
                    return Err(e);
                }
            };
            let answer = f(allowed, at)?;
            // SAFETY: the output is still valid for this callback.
            unsafe { output.write(DROPEFFECT(answer)) };
            Ok(())
        })
    }

    fn set_inactive(&self) {
        *self
            .hooks
            .hover
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    fn edit(&self) -> Result<std::cell::RefMut<'_, View>> {
        self.view
            .try_borrow_mut()
            .map_err(|_| Error::from(RPC_E_CALL_REJECTED))
    }

    fn clear_hover(&self) -> Result<()> {
        self.set_inactive();
        let dirty = self.edit()?.drop.leave();
        self.tell(dirty, None);
        Ok(())
    }

    fn record_hover(&self, pt: &POINTL, lit: Option<s3_logic::drag::Lit>) {
        let screen = (pt.x, pt.y);
        let mut hover = self
            .hooks
            .hover
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match lit {
            Some(lit) if !hover.is_some_and(|old| old.screen == screen && old.row == lit.row) => {
                *hover = Some(HoverPoint {
                    screen,
                    row: lit.row,
                    changed_at: Instant::now(),
                });
            }
            None => *hover = None,
            _ => {}
        }
    }

    /// Tells the application which rows changed, then asks for a frame (a no-op until the host
    /// has the hook). No borrow of the view is held here.
    fn tell(&self, dirty: Dirty, lit: Option<s3_logic::drag::Lit>) {
        if !dirty.is_empty() {
            (self.hooks.changed)(dirty, lit);
            self.hooks.frame_now.call();
        }
    }

    fn trace_hover(
        &self,
        event: &str,
        at: (f32, f32),
        keys: u32,
        allowed: u32,
        effect: u32,
        lit: Option<s3_logic::drag::Lit>,
    ) {
        trace(
            self.hooks.t0,
            format_args!(
                "OLE {event} at ({:.1}, {:.1}) logical px, keys {keys:#04x}, allowed {allowed:#04x}, \
             answered {}; {}",
                at.0,
                at.1,
                effect::label(effect),
                highlight(lit)
            ),
        );
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: OLE passes its effect in/out pointer for this callback.
        unsafe {
            self.effect_callback("DragEnter", pt, pdweffect, |allowed, at| {
                let has_files = pdataobj.as_ref().is_some_and(offers_files);
                let (e, dirty, lit) = {
                    let mut v = self.edit()?;
                    let list = v.list;
                    let (e, dirty) = v.drop.enter(
                        &list,
                        at,
                        Keys::from_mk(grfkeystate.0),
                        allowed,
                        has_files,
                        self.default,
                    );
                    (e, dirty, v.drop.lit())
                };
                self.record_hover(pt, lit);
                self.trace_hover("DragEnter", at, grfkeystate.0, allowed, e, lit);
                self.tell(dirty, lit);
                Ok(e)
            })
        }
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: OLE passes its effect in/out pointer for this callback.
        unsafe {
            self.effect_callback("DragOver", pt, pdweffect, |allowed, at| {
                let (e, dirty, lit) = {
                    let mut v = self.edit()?;
                    let list = v.list;
                    let (e, dirty) = v.drop.over(
                        &list,
                        at,
                        Keys::from_mk(grfkeystate.0),
                        allowed,
                        self.default,
                    );
                    (e, dirty, v.drop.lit())
                };
                self.record_hover(pt, lit);
                if !dirty.is_empty() {
                    self.trace_hover("DragOver", at, grfkeystate.0, allowed, e, lit);
                }
                self.tell(dirty, lit);
                Ok(e)
            })
        }
    }

    fn DragLeave(&self) -> Result<()> {
        self.callback("DragLeave", || {
            trace(self.hooks.t0, format_args!("OLE DragLeave"));
            self.clear_hover()
        })
    }

    fn Drop(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: OLE passes its effect in/out pointer for this callback.
        unsafe {
            self.effect_callback("Drop", pt, pdweffect, |allowed, at| {
                self.set_inactive();
                let (dropped, dirty) = {
                    let mut v = self.edit()?;
                    let list = v.list;
                    v.drop.finish(
                        &list,
                        at,
                        Keys::from_mk(grfkeystate.0),
                        allowed,
                        self.default,
                    )
                };
                // Copy the paths before the source can release the object (PLAN §3.8, L8).
                if let (Some(d), Some(obj)) = (dropped, pdataobj.as_ref()) {
                    match read_paths(obj) {
                        Ok(paths) => (self.hooks.dropped)(paths, d),
                        Err(e) => trace(self.hooks.t0, format_args!("CF_HDROP read failed: {e}")),
                    }
                }
                // Logging a drop performs no file operation. MOVE would let a source delete its files.
                self.trace_hover("Drop", at, grfkeystate.0, allowed, effect::NONE, None);
                self.tell(dirty, None);
                Ok(effect::NONE)
            })
        }
    }
}

/// Whether the data object offers files.
fn offers_files(obj: &IDataObject) -> bool {
    // SAFETY: a plain COM call with a local format.
    unsafe { obj.QueryGetData(&format(CF_HDROP.0)) }.is_ok()
}

/// The paths of a `CF_HDROP` in the data object, copied.
fn read_paths(obj: &IDataObject) -> Result<Vec<String>> {
    let fmt = format(CF_HDROP.0);
    // SAFETY: the medium is released below on every path; the lock is paired with an unlock.
    unsafe {
        let mut medium = obj.GetData(&fmt)?;
        let out = if medium.tymed != TYMED_HGLOBAL.0 as u32 {
            Err(Error::from(DV_E_TYMED))
        } else {
            let hg = medium.u.hGlobal;
            let size = GlobalSize(hg);
            let p = GlobalLock(hg) as *const u8;
            if p.is_null() {
                Err(Error::from(E_FAIL))
            } else {
                let r = hdrop::parse(std::slice::from_raw_parts(p, size))
                    .map_err(|_| Error::from(E_INVALIDARG));
                let _ = GlobalUnlock(hg);
                r
            }
        };
        ReleaseStgMedium(&mut medium);
        out
    }
}

// ---------------------------------------------------------------------------------------------
// The drag source: a data object with CF_HDROP, and the drop source
// ---------------------------------------------------------------------------------------------

#[implement(IDataObject)]
struct Files {
    /// The `CF_HDROP` block.
    hdrop: Vec<u8>,
    /// The private format by which mdfile will recognise its own drags (PLAN §3.7), and its
    /// payload (here the process id).
    own_fmt: u16,
    own: Vec<u8>,
}

impl Files {
    fn bytes_for(&self, f: &FORMATETC) -> std::result::Result<&[u8], HRESULT> {
        if f.dwAspect & DVASPECT_CONTENT.0 == 0 {
            return Err(DV_E_DVASPECT);
        }
        if f.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return Err(DV_E_TYMED);
        }
        if f.cfFormat == CF_HDROP.0 {
            Ok(&self.hdrop)
        } else if f.cfFormat == self.own_fmt {
            Ok(&self.own)
        } else {
            Err(DV_E_FORMATETC)
        }
    }
}

/// A movable global block holding `bytes`, which the receiver frees (`ReleaseStgMedium`).
fn global(bytes: &[u8]) -> Result<HGLOBAL> {
    // SAFETY: the block is `len` bytes and written once, under its lock.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for Files_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> Result<STGMEDIUM> {
        com("IDataObject::GetData", || {
            // SAFETY: a non-null pointer from OLE points to a readable format.
            let f = unsafe { pformatetcin.as_ref() }.ok_or_else(|| Error::from(E_POINTER))?;
            let bytes = self.bytes_for(f).map_err(Error::from)?;
            let mut m = STGMEDIUM::default();
            m.tymed = TYMED_HGLOBAL.0 as u32;
            m.u.hGlobal = global(bytes)?;
            Ok(m)
        })
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        com("IDataObject::GetDataHere", || Err(Error::from(E_NOTIMPL)))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        com_hr("IDataObject::QueryGetData", || {
            // SAFETY: a non-null pointer from OLE points to a readable format.
            let Some(format) = (unsafe { pformatetc.as_ref() }) else {
                return E_POINTER;
            };
            self.bytes_for(format).map_or_else(|hr| hr, |_| S_OK)
        })
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        com_hr("IDataObject::GetCanonicalFormatEtc", || {
            if out.is_null() {
                return E_POINTER;
            }
            // SAFETY: OLE passes a writable output format, potentially uninitialized.
            unsafe { std::ptr::addr_of_mut!((*out).ptd).write(std::ptr::null_mut()) };
            DATA_S_SAMEFORMATETC
        })
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        com("IDataObject::SetData", || Err(Error::from(E_NOTIMPL)))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        com("IDataObject::EnumFormatEtc", || {
            if dwdirection == DATADIR_GET.0 as u32 {
                // SAFETY: a plain call with a local array.
                unsafe { SHCreateStdEnumFmtEtc(&[format(CF_HDROP.0), format(self.own_fmt)]) }
            } else {
                Err(Error::from(E_NOTIMPL))
            }
        })
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
        com("IDataObject::DAdvise", || {
            Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
        })
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        com("IDataObject::DUnadvise", || {
            Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
        })
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        com("IDataObject::EnumDAdvise", || {
            Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
        })
    }
}

// Not agile, as the target above: it holds an `Rc`.
#[implement(IDropSource, Agile = false)]
struct Source {
    hooks: Rc<Hooks>,
    files: Arc<RunFiles>,
    pair: [&'static str; 2],
}

#[allow(non_snake_case)]
impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        com_hr("IDropSource::QueryContinueDrag", || {
            // Called on every move and key change while the drag runs: the source's own window can
            // be drawn again from here too (a no-op until the host has the hook).
            self.hooks.frame_now.call();
            if fescapepressed.as_bool() {
                DRAGDROP_S_CANCEL
            } else if grfkeystate.0 & MK_LBUTTON.0 == 0 {
                if let Err(e) = self.files.check_destination(self.pair) {
                    trace(
                        self.hooks.t0,
                        format_args!("cancelled at button release: {e}"),
                    );
                    return DRAGDROP_S_CANCEL;
                }
                trace(
                    self.hooks.t0,
                    format_args!(
                        "at release: destination has neither {} nor {}",
                        self.pair[0], self.pair[1]
                    ),
                );
                DRAGDROP_S_DROP
            } else {
                S_OK
            }
        })
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        com_hr("IDropSource::GiveFeedback", || DRAGDROP_S_USEDEFAULTCURSORS)
    }
}

/// How a `DoDragDrop` ended.
pub struct DragResult {
    pub hr: HRESULT,
    /// The effect the target reported (`DROPEFFECT_*`), 0 when cancelled.
    pub effect: u32,
}

impl DragResult {
    pub fn copied(&self) -> bool {
        self.hr == DRAGDROP_S_DROP && self.effect == effect::COPY
    }

    pub fn describe(&self) -> String {
        let how = if self.hr == DRAGDROP_S_DROP {
            "dropped".to_string()
        } else if self.hr == DRAGDROP_S_CANCEL {
            "cancelled".to_string()
        } else {
            format!("failed {:#010x}", self.hr.0)
        };
        format!(
            "{how} (HRESULT {:#010x}), effect {}",
            self.hr.0,
            effect::label(self.effect)
        )
    }
}

impl Registered {
    /// Runs the drag on the thread that holds this OLE registration.
    pub fn start_drag(
        &self,
        files: Arc<RunFiles>,
        pair: [&'static str; 2],
        hooks: Rc<Hooks>,
        allow_move: bool,
    ) -> std::result::Result<DragResult, String> {
        let paths = pair.map(|name| files.source.join(name));
        let [Some(a), Some(b)] = paths.each_ref().map(|path| path.to_str()) else {
            return Err("test path is not valid Unicode".into());
        };
        let block = hdrop::build(&[a, b]).map_err(|e| format!("CF_HDROP: {e:?}"))?;
        // SAFETY: a plain call with a constant name.
        let own_fmt = unsafe { RegisterClipboardFormatW(w!("mdfile.own-drag")) } as u16;
        let data: IDataObject = Files {
            hdrop: block,
            own_fmt,
            own: std::process::id().to_le_bytes().to_vec(),
        }
        .into();
        let source: IDropSource = Source { hooks, files, pair }.into();
        let mut got = DROPEFFECT(0);
        // SAFETY: both objects live until the call returns; `got` is a local.
        let allowed = effect::COPY
            | if allow_move {
                effect::MOVE
            } else {
                effect::NONE
            };
        let hr = unsafe { DoDragDrop(&data, &source, DROPEFFECT(allowed), &mut got) };
        Ok(DragResult { hr, effect: got.0 })
    }
}

// ---------------------------------------------------------------------------------------------
// Setting it up
// ---------------------------------------------------------------------------------------------

/// OLE initialised on this thread and our target registered on `hwnd`; undone when dropped.
pub struct Registered {
    hwnd: HWND,
}

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: the registration and OLE initialisation both belong to this thread.
        unsafe {
            let hr = raw::RevokeDragDrop(self.hwnd);
            line(format_args!(
                "RevokeDragDrop (spike target): {:#010x}",
                hr.0
            ));
            OleUninitialize();
        }
    }
}

/// `OleInitialize` on this (the UI) thread, the host's own drop target taken off the window,
/// ours put on. Call it from `App::start`: the window exists then.
pub fn register(
    hwnd: HWND,
    view: SharedView,
    hooks: Rc<Hooks>,
    default: u32,
) -> std::result::Result<Registered, String> {
    // SAFETY: OleInitialize is the documented first call of an OLE thread; success is balanced
    // by OleUninitialize on registration failure or in Registered's destructor.
    let hr = unsafe { raw::OleInitialize(std::ptr::null()) };
    line(format_args!("OleInitialize: {:#010x}", hr.0));
    match hr.ok() {
        Ok(()) => {}
        Err(e) if e.code() == RPC_E_CHANGED_MODE => {
            return Err("OleInitialize: this thread is already in the multithreaded apartment \
                        (RPC_E_CHANGED_MODE); something called CoInitializeEx(MULTITHREADED) on the \
                        UI thread"
                .into());
        }
        Err(e) => return Err(format!("OleInitialize: {e}")),
    }
    #[cfg(not(feature = "patched-toolkit"))]
    {
        // SAFETY: winit registered its target on this UI thread and window.
        let hr = unsafe { raw::RevokeDragDrop(hwnd) };
        line(format_args!(
            "RevokeDragDrop (winit target): {:#010x}",
            hr.0
        ));
    }
    #[cfg(feature = "patched-toolkit")]
    line(format_args!("winit drop target disabled in host config"));
    let target: IDropTarget = Target {
        hwnd,
        view,
        hooks,
        active: Cell::new(false),
        default,
    }
    .into();
    // SAFETY: a valid window of this thread and a live target (OLE keeps its own reference).
    let hr = unsafe { raw::RegisterDragDrop(hwnd, target.as_raw()) };
    line(format_args!(
        "RegisterDragDrop (spike target): {:#010x}",
        hr.0
    ));
    if let Err(e) = hr.ok() {
        // SAFETY: balance the successful OleInitialize above on this thread.
        unsafe { OleUninitialize() };
        return Err(format!("RegisterDragDrop: {e}"));
    }
    Ok(Registered { hwnd })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::FrameNow;
    use std::cell::Cell;
    use std::sync::Mutex;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

    fn target_for_test(
        hwnd: HWND,
        changed: impl Fn(Dirty, Option<s3_logic::drag::Lit>) + 'static,
    ) -> Target {
        let list = RowList {
            x: 0.0,
            top: 0.0,
            w: 100.0,
            row_h: 20.0,
            count: 2,
        };
        let mut drop = DropState::default();
        drop.enter(
            &list,
            (10.0, 10.0),
            Keys::default(),
            effect::COPY,
            true,
            effect::COPY,
        );
        Target {
            hwnd,
            view: Rc::new(RefCell::new(View { drop, list })),
            hooks: Rc::new(Hooks {
                t0: Instant::now(),
                hover: Mutex::new(None),
                changed: Box::new(changed),
                dropped: Box::new(|_, _| {}),
                frame_now: FrameNow::stopgap(),
            }),
            default: effect::COPY,
            active: Cell::new(false),
        }
    }

    #[test]
    fn nested_target_call_is_rejected_and_later_callbacks_work() {
        // Use coordinate conversion on the desktop HWND without sending any window events.
        let hwnd = unsafe { GetDesktopWindow() };
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        assert_ne!(dpi, 0);
        let mut point = POINT {
            x: 10,
            y: (30 * dpi / 96) as i32,
        };
        assert!(unsafe { ClientToScreen(hwnd, &mut point) }.as_bool());
        let point = POINTL {
            x: point.x,
            y: point.y,
        };
        let nested = Rc::new(RefCell::new(None::<IDropTarget>));
        let nested_target = nested.clone();
        let target = target_for_test(hwnd, move |_, lit| {
            if lit.is_some() {
                let target = nested_target.borrow().as_ref().unwrap().clone();
                let mut effect = DROPEFFECT(effect::COPY);
                let result = unsafe { target.DragOver(MODIFIERKEYS_FLAGS(0), point, &mut effect) };
                assert_eq!(result.unwrap_err().code(), RPC_E_CALL_REJECTED);
                assert_eq!(effect.0, effect::NONE);
            }
        });
        let view = target.view.clone();
        let target: IDropTarget = target.into();
        *nested.borrow_mut() = Some(target.clone());
        let mut output = DROPEFFECT(effect::COPY);
        let result = unsafe { target.DragOver(MODIFIERKEYS_FLAGS(0), point, &mut output) };
        nested.borrow_mut().take(); // break the test's temporary reference cycle
        result.unwrap();
        assert_eq!(output.0, effect::COPY);
        assert_eq!(view.borrow().drop.lit().unwrap().row, 1);
        unsafe { target.DragLeave() }.unwrap();
        assert!(view.borrow().drop.lit().is_none());
    }

    #[test]
    fn callback_panic_is_caught_with_disconnected_stderr() {
        const CHILD: &str = "MDFILE_S3_TEST_CALLBACK_CHILD";
        if std::env::var_os(CHILD).is_some() {
            crate::diagnostics::start().unwrap();
            let target: IDropTarget = target_for_test(HWND::default(), |_, _| {
                panic!("test panic from the OLE row hook")
            })
            .into();
            let result = unsafe { target.DragLeave() };
            assert_eq!(result.unwrap_err().code(), E_UNEXPECTED);
            unsafe { target.DragLeave() }.unwrap(); // guard released, no remaining hover
            line(format_args!("COM probe survived the panic"));
            return;
        }

        use std::fs::{self, OpenOptions};
        use std::process::{Command, Stdio};
        let name = format!(
            "s3-owner-callback-test-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(&name);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ole::tests::callback_panic_is_caught_with_disconnected_stderr",
            ])
            .env(CHILD, "1")
            .env("MDFILE_S3_RUN_LOG", &name)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stderr.take());
        let status = child.wait().unwrap();
        let log = fs::read_to_string(&path).unwrap();
        assert!(status.success(), "{status}\n{log}");
        assert!(
            log.contains("S3 panic on") && log.contains("ole.rs:") && log.contains("Backtrace:")
        );
        assert!(log.contains("S3 caught panic in DragLeave: test panic from the OLE row hook"));
        assert!(log.contains("COM probe survived the panic"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn point_failure_clears_the_effect_and_hover() {
        let list = RowList {
            x: 0.0,
            top: 0.0,
            w: 100.0,
            row_h: 20.0,
            count: 2,
        };
        let mut drop = DropState::default();
        drop.enter(
            &list,
            (10.0, 10.0),
            Keys::default(),
            effect::COPY,
            true,
            effect::COPY,
        );
        let repaints = Rc::new(Cell::new(0));
        let notified = repaints.clone();
        let target = Target {
            hwnd: HWND::default(),
            view: Rc::new(RefCell::new(View { drop, list })),
            hooks: Rc::new(Hooks {
                t0: Instant::now(),
                hover: Mutex::new(Some(HoverPoint {
                    screen: (10, 10),
                    row: 0,
                    changed_at: Instant::now(),
                })),
                changed: Box::new(move |_, lit| {
                    assert!(lit.is_none());
                    notified.set(notified.get() + 1);
                }),
                dropped: Box::new(|_, _| {}),
                frame_now: FrameNow::stopgap(),
            }),
            default: effect::COPY,
            active: Cell::new(false),
        };
        let mut output = DROPEFFECT(effect::COPY | effect::MOVE);
        assert!(
            unsafe {
                target.effect_callback("test", &POINTL::default(), &mut output, |_, _| {
                    Ok(effect::COPY)
                })
            }
            .is_err()
        );
        assert_eq!(output.0, effect::NONE);
        assert!(target.hooks.hover.lock().unwrap().is_none());
        assert!(target.view.borrow().drop.lit().is_none());
        assert_eq!(repaints.get(), 1);
    }
}
