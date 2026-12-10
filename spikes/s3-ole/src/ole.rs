//! The Windows side of spike S3: OLE on the UI thread, our own `IDropTarget` (with the pointer's
//! position), and a drag out with `DoDragDrop` of a `CF_HDROP` data object.
//!
//! Nothing here knows the toolkit. What it needs from it comes in as an `HWND`, a shared
//! [`View`] and [`Hooks`](crate::hooks::Hooks); what the host does not offer yet is in
//! `proposed.rs` and `hooks.rs`.
//!
//! API names and signatures are those of the `windows` crate 0.62.2 (read from its source).
//! Not compiled for Windows yet: the first build on the owner's PC may need small fixes.

use std::cell::RefCell;
use std::rc::Rc;

use s3_logic::coords;
use s3_logic::drag::DropState;
use s3_logic::effect::{self, Keys};
use s3_logic::hdrop;
use s3_logic::rows::RowList;
use windows::Win32::Foundation::{
    DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_DVASPECT, DV_E_FORMATETC, DV_E_TYMED, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY,
    HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, POINT, POINTL, RPC_E_CHANGED_MODE, S_OK,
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
    CF_HDROP, DROPEFFECT, DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget,
    IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium,
    RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use windows::core::{BOOL, Error, HRESULT, Ref, Result, implement, w};

use crate::hooks::Hooks;

/// What the drop target reads and writes, shared with the application's `draw`. All on the UI
/// thread (`Rc`, `RefCell`): no borrow may be held across a call into [`Hooks`].
pub struct View {
    pub drop: DropState,
    pub list: RowList,
    /// Device px per logical px; the application keeps it current in `draw`.
    pub scale: f64,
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
    /// The effect with no key held (PLAN: move on the same volume, copy otherwise; the spike
    /// does not know the volume of a foreign drag, so the caller says).
    default: u32,
}

impl Target {
    /// OLE's screen point as logical px in the client area.
    fn point(&self, pt: &POINTL) -> (f32, f32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        // SAFETY: a plain call with our own window and a local point.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut p) };
        coords::to_logical((p.x, p.y), self.view.borrow().scale)
    }

    /// Tells the application which rows changed, then asks for a frame (a no-op until the host
    /// has the hook). No borrow of the view is held here.
    fn tell(&self, dirty: s3_logic::drag::Dirty) {
        if !dirty.is_empty() {
            (self.hooks.changed)(dirty);
            self.hooks.frame_now.call();
        }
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
        let has_files = pdataobj.as_ref().is_some_and(offers_files);
        // SAFETY: OLE passes a valid effect pointer.
        let allowed = unsafe { (*pdweffect).0 };
        let at = self.point(pt);
        let (e, dirty) = {
            let mut v = self.view.borrow_mut();
            let list = v.list;
            v.drop.enter(
                &list,
                at,
                Keys::from_mk(grfkeystate.0),
                allowed,
                has_files,
                self.default,
            )
        };
        // SAFETY: as above.
        unsafe { *pdweffect = DROPEFFECT(e) };
        self.tell(dirty);
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: OLE passes a valid effect pointer.
        let allowed = unsafe { (*pdweffect).0 };
        let at = self.point(pt);
        let (e, dirty) = {
            let mut v = self.view.borrow_mut();
            let list = v.list;
            v.drop
                .over(&list, at, Keys::from_mk(grfkeystate.0), allowed, self.default)
        };
        // SAFETY: as above.
        unsafe { *pdweffect = DROPEFFECT(e) };
        self.tell(dirty);
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        let dirty = self.view.borrow_mut().drop.leave();
        self.tell(dirty);
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: OLE passes a valid effect pointer.
        let allowed = unsafe { (*pdweffect).0 };
        let at = self.point(pt);
        let (dropped, dirty) = {
            let mut v = self.view.borrow_mut();
            let list = v.list;
            v.drop
                .finish(&list, at, Keys::from_mk(grfkeystate.0), allowed, self.default)
        };
        if let Some(d) = dropped {
            // The paths are copied out of the data object here, before this call returns and the
            // source may let it go (PLAN §3.8, L8).
            if let Some(paths) = pdataobj.as_ref().and_then(|o| read_paths(o).ok()) {
                (self.hooks.dropped)(paths, d);
            }
        }
        // The spike only logs a drop; it copies and moves nothing. So it answers "nothing done"
        // whatever the keys said: a source told MOVE may delete its originals (IDropTarget::Drop
        // docs). The effect the keys chose is still shown on the row and in the log.
        // SAFETY: as above.
        unsafe { *pdweffect = DROPEFFECT(effect::NONE) };
        self.tell(dirty);
        Ok(())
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
        // SAFETY: OLE passes a valid format.
        let f = unsafe { &*pformatetcin };
        let bytes = self.bytes_for(f).map_err(Error::from)?;
        let mut m = STGMEDIUM::default();
        m.tymed = TYMED_HGLOBAL.0 as u32;
        m.u.hGlobal = global(bytes)?;
        Ok(m)
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        // SAFETY: OLE passes a valid format.
        match self.bytes_for(unsafe { &*pformatetc }) {
            Ok(_) => S_OK,
            Err(hr) => hr,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: OLE passes a valid output format.
        unsafe { (*out).ptd = std::ptr::null_mut() };
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        if dwdirection == DATADIR_GET.0 as u32 {
            // SAFETY: a plain call with a local array.
            unsafe { SHCreateStdEnumFmtEtc(&[format(CF_HDROP.0), format(self.own_fmt)]) }
        } else {
            Err(Error::from(E_NOTIMPL))
        }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }
}

// Not agile, as the target above: it holds an `Rc`.
#[implement(IDropSource, Agile = false)]
struct Source {
    hooks: Rc<Hooks>,
}

#[allow(non_snake_case)]
impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        // Called on every move and key change while the drag runs: the source's own window can
        // be drawn again from here too (a no-op until the host has the hook).
        self.hooks.frame_now.call();
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// How a `DoDragDrop` ended.
pub struct DragResult {
    pub hr: HRESULT,
    /// The effect the target reported (`DROPEFFECT_*`), 0 when cancelled.
    pub effect: u32,
}

impl DragResult {
    pub fn describe(&self) -> String {
        let how = if self.hr == DRAGDROP_S_DROP {
            "dropped".to_string()
        } else if self.hr == DRAGDROP_S_CANCEL {
            "cancelled".to_string()
        } else {
            format!("failed {:#010x}", self.hr.0)
        };
        format!("{how}, effect {}", effect::label(self.effect))
    }
}

/// Runs the drag of `paths` (full paths, files that exist) and returns when it ends. It runs
/// OLE's own loop on this thread: call it through the host's `modal` (`proposed.rs`).
pub fn start_drag(paths: &[&str], hooks: Rc<Hooks>) -> std::result::Result<DragResult, String> {
    let block = hdrop::build(paths).map_err(|e| format!("CF_HDROP: {e:?}"))?;
    // SAFETY: a plain call with a constant name.
    let own_fmt = unsafe { RegisterClipboardFormatW(w!("mdfile.own-drag")) } as u16;
    let data: IDataObject = Files {
        hdrop: block,
        own_fmt,
        own: std::process::id().to_le_bytes().to_vec(),
    }
    .into();
    let source: IDropSource = Source { hooks }.into();
    let mut got = DROPEFFECT(0);
    // SAFETY: both objects live until the call returns; `got` is a local.
    let hr = unsafe {
        DoDragDrop(
            &data,
            &source,
            DROPEFFECT(effect::COPY | effect::MOVE | effect::LINK),
            &mut got,
        )
    };
    Ok(DragResult { hr, effect: got.0 })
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
        // SAFETY: pairs the OleInitialize of `register` on this same thread. The revoke fails
        // harmlessly when the window is already gone (winit revokes at WM_DESTROY too).
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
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
    // SAFETY: OleInitialize is the documented first call of an OLE thread; a success (S_OK or
    // S_FALSE, already initialised by winit) is paired with OleUninitialize in `Registered`.
    match unsafe { OleInitialize(None) } {
        Ok(()) => {}
        Err(e) if e.code() == RPC_E_CHANGED_MODE => {
            return Err("OleInitialize: this thread is already in the multithreaded apartment \
                        (RPC_E_CHANGED_MODE); something called CoInitializeEx(MULTITHREADED) on the \
                        UI thread"
                .into());
        }
        Err(e) => return Err(format!("OleInitialize: {e}")),
    }
    let reg = Registered { hwnd };
    crate::proposed::release_winit_drop_target(hwnd);
    let target: IDropTarget = Target {
        hwnd,
        view,
        hooks,
        default,
    }
    .into();
    // SAFETY: a valid window of this thread and a live target (OLE keeps its own reference).
    unsafe { RegisterDragDrop(hwnd, &target) }.map_err(|e| format!("RegisterDragDrop: {e}"))?;
    Ok(reg)
}
