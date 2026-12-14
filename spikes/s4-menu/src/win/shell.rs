//! The shell's context menu for several items: bind, `QueryContextMenu` into a menu that is never
//! shown, walk it into a `tree::Menu`, fill submenus with `WM_INITMENUPOPUP` through
//! `IContextMenu2/3`, invoke by id, and the native popup as the fallback.
//!
//! The calls are Sprawl's (`ref/sprawl/crates/sprawl/src/shellmenu.rs`), extended from one item
//! to several children of one parent, and from showing the menu to reading it.
//! NOT COMPILED HERE (Linux): checked by hand against windows 0.62.2.

use std::cell::RefCell;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID, HSTRING, PCSTR, PCWSTR, PSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IDataObject, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ExplorerBrowser, IExplorerBrowser, IFolderView, ILClone, ILRemoveLastID, IShellView, EBO_NOPERSISTVIEWSTATE, EBO_NOTRAVELLOG, FOLDERSETTINGS, FVM_DETAILS, SVGIO_ALLVIEW, SVGIO_SELECTION,
    SVSI_SELECT,
};
use windows::Win32::UI::Shell::{IContextMenu, IContextMenu2, IContextMenu3, IShellExtInit, IShellFolder, SHBindToParent, SHParseDisplayName, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, DispatchMessageW, GetCursorPos, GetMenuItemCount, GetMenuItemInfoW, GetSubMenu, PeekMessageW, PostMessageW, PostQuitMessage, SetForegroundWindow, TrackPopupMenuEx,
    HMENU, MENUITEMINFOW, MENU_ITEM_MASK, MSG, PM_REMOVE, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL, WM_QUIT,
};

use crate::pixels::{bgra_to_rgba, Alpha};
use crate::protocol::BuildTimes;
use crate::session::ms;
use crate::tree::{bitmap_ref, offset_of, BitmapRef, Filled, Icon, Item, Kind, Raw, Sub, FIRST_ID, LAST_ID, MFT_SEPARATOR};

// MENUITEMINFO fMask bits (WinUser.h)
const MIIM_STATE: u32 = 0x0001;
const MIIM_ID: u32 = 0x0002;
const MIIM_SUBMENU: u32 = 0x0004;
const MIIM_CHECKMARKS: u32 = 0x0008;
const MIIM_STRING: u32 = 0x0040;
const MIIM_BITMAP: u32 = 0x0080;
const MIIM_FTYPE: u32 = 0x0100;
const WM_INITMENUPOPUP: u32 = 0x0117;
/// A label longer than this is not a menu label; refuse rather than allocate what a bad handler says.
const MAX_LABEL: u32 = 4096;

/// The ID lists the menu was made from: freed after the menu's interfaces are released.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for p in &self.0 {
            unsafe { CoTaskMemFree(Some(*p as *const c_void)) };
        }
    }
}

struct Browser(IExplorerBrowser);

#[derive(Clone, Copy)]
pub enum Source {
    Folder,
    ExplorerView,
    Extension(GUID),
}

/// Initialize a single installed extension with a real shell selection, with no registry
/// changes and without asking for the aggregate IContextMenu.
unsafe fn extension_menu(clsid: GUID, owner: HWND, folder: &IShellFolder, first: *const ITEMIDLIST, children: &[*const ITEMIDLIST]) -> windows::core::Result<IContextMenu> {
    unsafe {
        let parent = ILClone(first);
        if parent.is_null() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY));
        }
        let _parent = Pidls(vec![parent]);
        ILRemoveLastID(Some(parent)).ok()?;
        let selection: IDataObject = folder.GetUIObjectOf(owner, children, None)?;
        eprintln!("Isolated handler: creating COM object");
        let init: IShellExtInit = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER)?;
        eprintln!("Isolated handler: initializing selection");
        init.Initialize(Some(parent), &selection, None)?;
        init.cast()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Destroy();
        }
    }
}

/// Reference menu from the selection in an Explorer shell view hosted in our hidden window.
/// Never changes the selection or focus of the owner's Explorer windows.
fn explorer_selection(owner: HWND, first: *const ITEMIDLIST, children: &[*const ITEMIDLIST]) -> windows::core::Result<(IContextMenu, Browser)> {
    unsafe {
        let parent = ILClone(first);
        if parent.is_null() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY));
        }
        let _parent = Pidls(vec![parent]);
        ILRemoveLastID(Some(parent)).ok()?;
        let browser: IExplorerBrowser = CoCreateInstance(&ExplorerBrowser, None, CLSCTX_INPROC_SERVER)?;
        let rect = RECT {
            left: 0,
            top: 0,
            right: 640,
            bottom: 480,
        };
        let settings = FOLDERSETTINGS {
            ViewMode: FVM_DETAILS.0 as u32,
            fFlags: 0,
        };
        browser.Initialize(owner, &rect, Some(&settings))?;
        let browser = Browser(browser);
        browser.0.SetOptions(EBO_NOPERSISTVIEWSTATE | EBO_NOTRAVELLOG)?;
        browser.0.BrowseToIDList(parent, 0)?;
        let view: IShellView = browser.0.GetCurrentView()?;
        let folder_view = view.cast::<IFolderView>()?;
        let deadline = Instant::now() + Duration::from_millis(800);
        // The first navigation creates the view synchronously. Item enumeration posts results later.
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return Err(windows::core::Error::new(windows::Win32::Foundation::E_ABORT, "helper quitting"));
                }
                DispatchMessageW(&msg);
                if Instant::now() >= deadline {
                    break;
                }
            }
            for &child in children {
                view.SelectItem(child, SVSI_SELECT.0 as u32)?;
            }
            let selected = folder_view.ItemCount(SVGIO_SELECTION)?;
            if selected == children.len() as i32 {
                break;
            }
            if Instant::now() >= deadline {
                let available = folder_view.ItemCount(SVGIO_ALLVIEW)?;
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_FAIL,
                    format!("Explorer view selected {selected} of {} items ({available} in view)", children.len()),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let menu = view.GetItemObject(SVGIO_SELECTION)?;
        Ok((menu, browser))
    }
}

/// A built menu, kept alive until mdfile's menu closes (PLAN §7 step 4).
/// Field order matters: the interfaces are released before the ID lists are freed.
pub struct Built {
    pub cm: IContextMenu,
    pub c2: Option<IContextMenu2>,
    pub c3: Option<IContextMenu3>,
    pub menu: HMENU,
    /// Ids the handlers took: the low word of `QueryContextMenu`'s result (as in Sprawl).
    pub taken: u32,
    _browser: Option<Browser>,
    _pidls: Pidls,
}

impl Drop for Built {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.menu);
        }
    }
}

/// Bind `paths` (children of one folder), get their `IContextMenu` and let the handlers fill a
/// menu. `owner` parents whatever the handlers show. The hooks simulate a hung or crashing
/// extension right after `QueryContextMenu`.
pub fn build(paths: &[String], owner: HWND, cmf: u32, stall_ms: u64, crash: bool, times: &mut BuildTimes, source: Source) -> Result<Built, String> {
    if paths.is_empty() {
        return Err("no paths".into());
    }
    if paths.len() > 1 && !crate::report::same_parent(paths) {
        return Err("the paths do not share one folder".into());
    }
    let t0 = Instant::now();
    unsafe {
        let mut pidls = Pidls(Vec::with_capacity(paths.len()));
        let mut children: Vec<*const ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut folder: Option<IShellFolder> = None;
        for p in paths {
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None).map_err(|e| format!("{p}: Windows couldn't find it ({e})"))?;
            pidls.0.push(pidl);
            let mut last: *mut ITEMIDLIST = std::ptr::null_mut();
            // each child's last ID is relative to the shared parent; the first bound parent serves all
            let f: IShellFolder = SHBindToParent(pidl, Some(&mut last)).map_err(|e| format!("{p}: bind to parent: {e}"))?;
            if folder.is_none() {
                folder = Some(f);
            }
            children.push(last as *const ITEMIDLIST);
        }
        let folder = folder.expect("at least one path");
        let (cm, browser) = match source {
            Source::ExplorerView => {
                let (cm, browser) = explorer_selection(owner, pidls.0[0], &children).map_err(|e| format!("Explorer selection: {e}"))?;
                (cm, Some(browser))
            }
            Source::Extension(clsid) => (extension_menu(clsid, owner, &folder, pidls.0[0], &children).map_err(|e| format!("Isolated handler: {e}"))?, None),
            Source::Folder => (folder.GetUIObjectOf(owner, &children, None).map_err(|e| format!("GetUIObjectOf: {e}"))?, None),
        };
        times.bind_ms = ms(t0.elapsed());
        let menu = CreatePopupMenu().map_err(|e| e.to_string())?;
        let t1 = Instant::now();
        if !matches!(source, Source::Folder) {
            eprintln!("Reference: entering QueryContextMenu");
        }
        let q = cm.QueryContextMenu(menu, 0, FIRST_ID, LAST_ID, cmf);
        if !matches!(source, Source::Folder) {
            eprintln!("Reference: QueryContextMenu returned");
        }
        times.query_ms = ms(t1.elapsed());
        if q.is_err() {
            let _ = DestroyMenu(menu);
            return Err(format!("QueryContextMenu: {q}"));
        }
        if crash {
            std::process::abort();
        }
        if stall_ms > 0 {
            std::thread::sleep(Duration::from_millis(stall_ms));
        }
        Ok(Built {
            c2: cm.cast::<IContextMenu2>().ok(),
            c3: cm.cast::<IContextMenu3>().ok(),
            cm,
            menu,
            taken: (q.0 as u32) & 0xFFFF,
            _browser: browser,
            _pidls: pidls,
        })
    }
}

/// Read every entry of `h` (one level; submenus are filled on demand by `expand`).
pub fn walk(b: &Built, h: HMENU, icons: bool) -> Vec<Item> {
    let n = unsafe { GetMenuItemCount(Some(h)) };
    (0..n.max(0) as u32).map(|pos| read_item(b, h, pos, icons)).collect()
}

fn read_item(b: &Built, h: HMENU, pos: u32, icons: bool) -> Item {
    let size = std::mem::size_of::<MENUITEMINFOW>() as u32;
    let mut mii = MENUITEMINFOW {
        cbSize: size,
        fMask: MENU_ITEM_MASK(MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP | MIIM_CHECKMARKS),
        ..Default::default()
    };
    // with dwTypeData null, cch comes back as the label's length
    if unsafe { GetMenuItemInfoW(h, pos, true, &mut mii) }.is_err() {
        return Item::unreadable(pos);
    }
    let mut text = String::new();
    if mii.fType.0 & MFT_SEPARATOR == 0 && mii.cch > 0 && mii.cch < MAX_LABEL {
        let mut buf = vec![0u16; mii.cch as usize + 1];
        let mut m2 = MENUITEMINFOW {
            cbSize: size,
            fMask: MENU_ITEM_MASK(MIIM_STRING),
            dwTypeData: PWSTR(buf.as_mut_ptr()),
            cch: buf.len() as u32,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(h, pos, true, &mut m2) }.is_ok() {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            text = String::from_utf16_lossy(&buf[..n]);
        }
    }
    let raw = Raw {
        ftype: mii.fType.0,
        fstate: mii.fState.0,
        id: mii.wID,
        has_submenu: !mii.hSubMenu.0.is_null(),
        text,
        hbmp_item: mii.hbmpItem.0 as isize,
        hbmp_unchecked: mii.hbmpUnchecked.0 as isize,
    };
    let mut item = Item::from_raw(pos, &raw);
    if item.kind != Kind::Separator && !raw.has_submenu {
        if let Some(off) = offset_of(mii.wID, b.taken) {
            item.verb = unsafe { verb_of(&b.cm, off as usize) };
        }
    }
    if icons && item.bitmap == BitmapRef::Real {
        let (hb, from) = if bitmap_ref(raw.hbmp_item) == BitmapRef::Real {
            (mii.hbmpItem, "item")
        } else {
            (mii.hbmpUnchecked, "unchecked")
        };
        match unsafe { read_icon(hb) } {
            Ok((w, h, src_bpp, rgba, alpha)) => {
                item.icon = Some(Icon {
                    w,
                    h,
                    src_bpp,
                    alpha,
                    from: from.into(),
                    rgba_b64: crate::b64::encode(&rgba),
                })
            }
            Err(e) => item.icon_error = Some(e),
        }
    }
    if raw.has_submenu {
        let at_build = unsafe { GetMenuItemCount(Some(mii.hSubMenu)) };
        item.sub = Some(Sub {
            count_at_build: at_build.max(0) as u32,
            filled: None,
        });
    }
    item
}

/// The verb of the command at offset `off` ("delete", "rename"...), when it has one.
/// Sprawl's `verb_of`, plus the ANSI form some older handlers only answer.
unsafe fn verb_of(cm: &IContextMenu, off: usize) -> Option<String> {
    // MAX_PATH and more: some handlers write past the size they are given
    let mut buf = [0u16; 1024];
    // GCS_VERBW
    if unsafe { cm.GetCommandString(off, 0x4, None, PSTR(buf.as_mut_ptr().cast()), 260) }.is_ok() {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        if n > 0 {
            return Some(String::from_utf16_lossy(&buf[..n]));
        }
    }
    let mut a = [0u8; 1024];
    // GCS_VERBA
    unsafe { cm.GetCommandString(off, 0x0, None, PSTR(a.as_mut_ptr()), 260) }.ok()?;
    let n = a.iter().position(|&c| c == 0).unwrap_or(0);
    (n > 0).then(|| String::from_utf8_lossy(&a[..n]).into_owned())
}

/// A menu bitmap's pixels: asked for as 32-bit top-down BGRA whatever the bitmap is, then
/// converted (pixels::bgra_to_rgba guesses what its alpha means).
unsafe fn read_icon(hb: HBITMAP) -> Result<(u32, u32, u16, Vec<u8>, Alpha), String> {
    let mut bm = BITMAP::default();
    let got = unsafe { GetObjectW(HGDIOBJ::from(hb), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut BITMAP as *mut c_void)) };
    if got == 0 {
        return Err("GetObject failed".into());
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if w <= 0 || h <= 0 || w > 256 || h > 256 {
        return Err(format!("size {w}x{h}"));
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let lines = unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, hb, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        n
    };
    if lines != h {
        return Err(format!("GetDIBits returned {lines} of {h} scan lines"));
    }
    let (rgba, alpha) = bgra_to_rgba(&px, w as u32, h as u32, w as usize * 4, false, bm.bmBitsPixel).ok_or("short pixel buffer")?;
    Ok((w as u32, h as u32, bm.bmBitsPixel, rgba, alpha))
}

/// The submenu at `path` (positions from the root) and its own position in its parent.
fn submenu_at(root: HMENU, path: &[u32]) -> Result<(HMENU, u32), String> {
    if path.is_empty() {
        return Err("empty path".into());
    }
    let mut h = root;
    for &p in path {
        let s = unsafe { GetSubMenu(h, p as i32) };
        if s.0.is_null() {
            return Err(format!("no submenu at {path:?}"));
        }
        h = s;
    }
    Ok((h, *path.last().expect("not empty")))
}

/// Fill the submenu at `path`: send it "about to open" through `IContextMenu3` (or 2), as
/// Explorer's menu loop would, then read it.
pub fn expand(b: &Built, path: &[u32], icons: bool) -> Result<Filled, String> {
    let (h, pos) = if path.is_empty() { (b.menu, 0) } else { submenu_at(b.menu, path)? };
    let t = Instant::now();
    let before = unsafe { GetMenuItemCount(Some(h)) }.max(0) as u32;
    // wParam: the submenu; lParam: MAKELPARAM(its position, FALSE = not the window menu)
    let (w, l) = (WPARAM(h.0 as usize), LPARAM(pos as isize));
    let via = unsafe {
        if let Some(c3) = &b.c3 {
            let mut r = LRESULT(0);
            match c3.HandleMenuMsg2(WM_INITMENUPOPUP, w, l, Some(&mut r)) {
                Ok(()) => "3".to_string(),
                Err(e) => format!("3 (failed: {e})"),
            }
        } else if let Some(c2) = &b.c2 {
            match c2.HandleMenuMsg(WM_INITMENUPOPUP, w, l) {
                Ok(()) => "2".to_string(),
                Err(e) => format!("2 (failed: {e})"),
            }
        } else {
            "none".to_string()
        }
    };
    let after = unsafe { GetMenuItemCount(Some(h)) }.max(0) as u32;
    let items = walk(b, h, icons);
    Ok(Filled {
        count_before: before,
        count_after: after,
        via,
        ms: ms(t.elapsed()),
        items,
    })
}

/// Run command `cmd` (a `wID` from the walk). Sprawl's `CMINVOKECOMMANDINFOEX`, unchanged.
pub fn invoke(b: &Built, file: &crate::fixture::CheckedFile, owner: HWND, cmd: u32, starting: impl FnOnce()) -> Result<Option<String>, String> {
    let off = offset_of(cmd, b.taken).ok_or_else(|| format!("id {cmd} is not one of the handlers' ({} taken)", b.taken))?;
    unsafe {
        let verb = verb_of(&b.cm, off as usize);
        if !verb.as_deref().is_some_and(|verb| file.allows(verb)) {
            return Err("command has no allowlisted canonical verb for this fixture type".into());
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            // CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE
            fMask: 0x4000 | 0x2000_0000,
            hwnd: owner,
            lpVerb: PCSTR(off as usize as *const u8),
            lpVerbW: PCWSTR(off as usize as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: pt,
            ..Default::default()
        };
        starting();
        b.cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO).map_err(|e| e.to_string())?;
        Ok(verb)
    }
}

/// The verb of a chosen id, for the report.
pub fn verb_for(b: &Built, cmd: u32) -> Option<String> {
    offset_of(cmd, b.taken).and_then(|off| unsafe { verb_of(&b.cm, off as usize) })
}

thread_local! {
    /// The popup's handler, for the window messages its submenus need while it is open
    /// (Sprawl's OPEN).
    static OPEN: RefCell<Option<(Option<IContextMenu3>, Option<IContextMenu2>)>> = const { RefCell::new(None) };
}

/// WM_INITMENUPOPUP, WM_DRAWITEM, WM_MEASUREITEM, WM_MENUCHAR for the open popup's handler, from
/// the owner window's procedure. None when not handled (pass to DefWindowProc).
pub fn forward_menu_msg(m: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    if !matches!(m, 0x0117 | 0x002B | 0x002C | 0x0120) {
        return None;
    }
    OPEN.with(|o| {
        let o = o.borrow();
        let (c3, c2) = o.as_ref()?;
        if let Some(c3) = c3 {
            let mut r = LRESULT(0);
            return unsafe { c3.HandleMenuMsg2(m, w, l, Some(&mut r)) }.ok().map(|_| r);
        }
        unsafe { c2.as_ref()?.HandleMenuMsg(m, w, l) }.ok().map(|_| LRESULT(0))
    })
}

/// The fallback: show the built menu as the native popup at screen (x, y), owned by `win` (a
/// window of this thread). Returns the chosen id, whether `win` could take the foreground first
/// (without it the popup does not close on a click outside: KB 135788), and how long it was open.
pub fn popup(b: &Built, win: HWND, x: i32, y: i32, tracking: impl Fn(bool)) -> (Option<u32>, bool, f64) {
    OPEN.with(|o| *o.borrow_mut() = Some((b.c3.clone(), b.c2.clone())));
    let got_fg = unsafe { SetForegroundWindow(win) }.as_bool();
    tracking(true);
    let t = Instant::now();
    let id = unsafe { TrackPopupMenuEx(b.menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, win, None) }.0 as u32;
    let open_ms = ms(t.elapsed());
    tracking(false);
    // the documented way to make the next click outside a later popup work
    let _ = unsafe { PostMessageW(Some(win), WM_NULL, WPARAM(0), LPARAM(0)) };
    OPEN.with(|o| *o.borrow_mut() = None);
    ((id != 0).then_some(id), got_fg, open_ms)
}
