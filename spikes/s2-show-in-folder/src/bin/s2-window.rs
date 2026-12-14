#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

#[path = "../browser_app.rs"]
mod browser_app;
#[path = "../../../s1-handler-keys/src/guest_identity.rs"]
mod guest_identity;
#[path = "../pidl_input.rs"]
mod pidl_input;

use pidl_input::Pidl;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::ptr::null_mut;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Controls::LPFNSVADDPROPSHEETPAGE;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{_SVGIO, *};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{
    BOOL, BSTR, Error, GUID, HRESULT, HSTRING, IUnknownImpl, Interface, PCWSTR, Ref, Result,
    implement, w,
};

fn log(message: &str) {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    if let Ok(mut file) = OpenOptions::new()
        .append(true)
        .create(true)
        .open("s2-window.log")
    {
        let line = format!(
            "{}.{:03}Z pid={} {message}\r\n",
            time.as_secs(),
            time.subsec_millis(),
            std::process::id()
        );
        let _ = file.write_all(line.as_bytes());
    }
}

#[implement(IWebBrowserApp, IServiceProvider, IShellView, Agile = false)]
struct Window {
    hwnd: HWND,
    folder: Pidl,
}

impl Window {
    fn selection(&self, child: *const ITEMIDLIST, flags: u32, method: &str) -> Result<()> {
        if child.is_null() {
            log(&format!("{method} item=<null> flags={flags:#x}"));
            return Ok(());
        }
        unsafe {
            // The view can be called with either an item already rooted at the
            // registered folder or a single child identifier.
            let combined;
            let absolute = if ILIsParent(self.folder.0, child, false).as_bool() {
                child
            } else {
                combined = Pidl(ILCombine(Some(self.folder.0), Some(child)));
                if combined.0.is_null() {
                    return Err(Error::from_hresult(E_OUTOFMEMORY));
                }
                combined.0
            };
            let name = SHGetNameFromIDList(absolute, SIGDN_FILESYSPATH)?;
            let path = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));
            log(&format!("{method} item={:?} flags={flags:#x}", path?));
        }
        Ok(())
    }
}

impl IDispatch_Impl for Window_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        unsupported()
    }
    fn GetIDsOfNames(
        &self,
        _: *const GUID,
        _: *const PCWSTR,
        _: u32,
        _: u32,
        _: *mut i32,
    ) -> Result<()> {
        unsupported()
    }
    fn Invoke(
        &self,
        member: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        _: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> Result<()> {
        log(&format!("IDispatch::Invoke {member}"));
        unsupported()
    }
}

impl IServiceProvider_Impl for Window_Impl {
    fn QueryService(
        &self,
        service: *const GUID,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        unsafe {
            log(&format!(
                "QueryService service={:?} iid={:?}",
                *service, *iid
            ));
            *out = null_mut();
            // Explorer asks the document for SID_SFolderView, whose GUID is
            // IID_IFolderView, and requests IShellView from that service.
            if *service == IFolderView::IID && *iid == IShellView::IID {
                self.to_interface::<IShellView>().query(iid, out).ok()
            } else {
                Err(Error::from_hresult(E_NOINTERFACE))
            }
        }
    }
}

impl IOleWindow_Impl for Window_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        log("IOleWindow::GetWindow");
        Ok(self.hwnd)
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        unsupported()
    }
}

impl IShellView_Impl for Window_Impl {
    fn SelectItem(&self, child: *const ITEMIDLIST, flags: u32) -> Result<()> {
        self.selection(child, flags, "IShellView::SelectItem")
    }
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        E_NOTIMPL
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        unsupported()
    }
    fn UIActivate(&self, state: u32) -> Result<()> {
        log(&format!("IShellView::UIActivate state={state:#x}"));
        Ok(())
    }
    fn Refresh(&self) -> Result<()> {
        unsupported()
    }
    fn CreateViewWindow(
        &self,
        _: Ref<IShellView>,
        _: *const FOLDERSETTINGS,
        _: Ref<IShellBrowser>,
        _: *const RECT,
    ) -> Result<HWND> {
        unsupported()
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        unsupported()
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        unsupported()
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        unsupported()
    }
    fn SaveViewState(&self) -> Result<()> {
        unsupported()
    }
    fn GetItemObject(&self, kind: &_SVGIO, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        unsafe {
            log(&format!(
                "IShellView::GetItemObject type={} iid={:?}",
                kind.0, *iid
            ));
            *out = null_mut();
        }
        unsupported()
    }
}

fn unsupported<T>() -> Result<T> {
    Err(Error::from_hresult(E_NOTIMPL))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_CLOSE {
            // Exit the owning STA's loop without letting DefWindowProc destroy the HWND.
            PostQuitMessage(0);
            LRESULT(0)
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

fn run(folder: &HSTRING, mode: Option<&str>) -> Result<()> {
    unsafe {
        let pidl = Pidl::parse(folder, mode)?;
        let class = w!("MdfileS2ShellWindow");
        if RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: class,
            ..Default::default()
        }) == 0
        {
            return Err(Error::from_thread());
        }

        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let mut location = if mode.is_some() {
            InitVariantFromBuffer(pidl.0.cast(), ILGetSize(Some(pidl.0)))?
        } else {
            let mut bstr = VARIANT::default();
            bstr.Anonymous.Anonymous = ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BSTR,
                Anonymous: VARIANT_0_0_0 {
                    bstrVal: ManuallyDrop::new(BSTR::from(folder.to_string())),
                },
                ..Default::default()
            });
            bstr
        };
        let pending_result =
            windows.RegisterPending(GetCurrentThreadId() as i32, &location, &empty, SWC_BROWSER);
        let clear_result = VariantClear(&mut location);
        let mut pending = Some(pending_result?);
        let mut registered = None;
        let mut created_hwnd = None;
        let result = (|| {
            clear_result?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!("mdfile S2 shell window"),
                WS_OVERLAPPEDWINDOW,
                20,
                40,
                420,
                220,
                None,
                None,
                None,
                None,
            )?;
            created_hwnd = Some(hwnd);
            let browser: IWebBrowserApp = Window { hwnd, folder: pidl }.into();
            let dispatch: IDispatch = browser.cast()?;
            let cookie = windows.Register(&dispatch, hwnd.0 as i32, SWC_BROWSER)?;
            registered = Some(cookie);
            log(&format!(
                "registered folder={folder:?} hwnd={hwnd:?} pending={pending:?} cookie={cookie} mode={mode:?}"
            ));
            if pending != Some(cookie) {
                log("Register returned a different cookie; revoking both");
                return Err(Error::from_hresult(E_UNEXPECTED));
            }
            pending = None;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let mut msg = MSG::default();
            loop {
                match GetMessageW(&mut msg, None, 0, 0).0 {
                    -1 => {
                        let error = Error::from_thread();
                        log(&format!("GetMessageW returned -1: {error:?}"));
                        return Err(error);
                    }
                    0 => return Ok(()),
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        })();

        // Window messages and both registration calls belong to this STA.
        // Attempt revocation for every owned cookie while the HWND is live.
        let mut cleanup = Ok(());
        for cookie in [registered, pending].into_iter().flatten() {
            let revoked = windows.Revoke(cookie);
            log(&format!("revoke cookie={cookie} result={revoked:?}"));
            cleanup = cleanup.and(revoked);
        }
        if let Some(hwnd) = created_hwnd {
            let destroyed = DestroyWindow(hwnd);
            if let Err(error) = &destroyed {
                log(&format!("DestroyWindow hwnd={hwnd:?} failed: {error:?}"));
            }
            cleanup = cleanup.and(destroyed);
        }
        // Local interfaces, including IShellWindows, drop before main uninitializes COM.
        result.and(cleanup)
    }
}
fn main() {
    let identity = match guest_identity::confirm_guest() {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    let mut args = std::env::args_os().skip(1);
    let Some(folder) = args.next() else {
        return;
    };
    let mode = args
        .next()
        .map(|s| s.into_string().expect("use desktop or ilcreate"));
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if std::env::set_current_dir(exe.parent().unwrap_or(Path::new("."))).is_err() {
        return;
    }
    log(identity);
    unsafe {
        let result = CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .and_then(|()| {
                let result = run(&HSTRING::from(folder), mode.as_deref());
                CoUninitialize();
                result
            });
        log(&format!("exit {result:?}"));
    }
}
