use super::{Window_Impl, log, unsupported};
use windows::Win32::Foundation::{SHANDLE_PTR, VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::{Com::IDispatch, Variant::VARIANT};
use windows::Win32::UI::Shell::{IWebBrowser_Impl, IWebBrowserApp, IWebBrowserApp_Impl};
use windows::core::{BSTR, IUnknownImpl, Interface, Result};

// The shell obtains this automation interface from the registered dispatch.
// Only the small subset relevant to the reveal test has behavior.
impl IWebBrowser_Impl for Window_Impl {
    fn Document(&self) -> Result<IDispatch> {
        log("IWebBrowser::Document");
        self.to_interface::<IWebBrowserApp>().cast()
    }
    fn TopLevelContainer(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn Busy(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn GoBack(&self) -> Result<()> {
        unsupported()
    }
    fn GoForward(&self) -> Result<()> {
        unsupported()
    }
    fn GoHome(&self) -> Result<()> {
        unsupported()
    }
    fn GoSearch(&self) -> Result<()> {
        unsupported()
    }
    fn Navigate(
        &self,
        _: &BSTR,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
    ) -> Result<()> {
        unsupported()
    }
    fn Refresh(&self) -> Result<()> {
        unsupported()
    }
    fn Refresh2(&self, _: *const VARIANT) -> Result<()> {
        unsupported()
    }
    fn Stop(&self) -> Result<()> {
        unsupported()
    }
    fn Application(&self) -> Result<IDispatch> {
        unsupported()
    }
    fn Parent(&self) -> Result<IDispatch> {
        unsupported()
    }
    fn Container(&self) -> Result<IDispatch> {
        unsupported()
    }
    fn Type(&self) -> Result<BSTR> {
        unsupported()
    }
    fn Left(&self) -> Result<i32> {
        unsupported()
    }
    fn SetLeft(&self, _: i32) -> Result<()> {
        unsupported()
    }
    fn Top(&self) -> Result<i32> {
        unsupported()
    }
    fn SetTop(&self, _: i32) -> Result<()> {
        unsupported()
    }
    fn Width(&self) -> Result<i32> {
        unsupported()
    }
    fn SetWidth(&self, _: i32) -> Result<()> {
        unsupported()
    }
    fn Height(&self) -> Result<i32> {
        unsupported()
    }
    fn SetHeight(&self, _: i32) -> Result<()> {
        unsupported()
    }
    fn LocationName(&self) -> Result<BSTR> {
        unsupported()
    }
    fn LocationURL(&self) -> Result<BSTR> {
        unsupported()
    }
}

impl IWebBrowserApp_Impl for Window_Impl {
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        log("IWebBrowserApp::HWND");
        Ok(SHANDLE_PTR(self.hwnd.0 as isize))
    }
    fn Quit(&self) -> Result<()> {
        unsupported()
    }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()> {
        unsupported()
    }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()> {
        unsupported()
    }
    fn GetProperty(&self, _: &BSTR) -> Result<VARIANT> {
        unsupported()
    }
    fn Name(&self) -> Result<BSTR> {
        unsupported()
    }
    fn FullName(&self) -> Result<BSTR> {
        unsupported()
    }
    fn Path(&self) -> Result<BSTR> {
        unsupported()
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        unsupported()
    }
    fn SetVisible(&self, _: VARIANT_BOOL) -> Result<()> {
        unsupported()
    }
    fn StatusBar(&self) -> Result<VARIANT_BOOL> {
        unsupported()
    }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()> {
        unsupported()
    }
    fn StatusText(&self) -> Result<BSTR> {
        unsupported()
    }
    fn SetStatusText(&self, _: &BSTR) -> Result<()> {
        unsupported()
    }
    fn ToolBar(&self) -> Result<i32> {
        unsupported()
    }
    fn SetToolBar(&self, _: i32) -> Result<()> {
        unsupported()
    }
    fn MenuBar(&self) -> Result<VARIANT_BOOL> {
        unsupported()
    }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()> {
        unsupported()
    }
    fn FullScreen(&self) -> Result<VARIANT_BOOL> {
        unsupported()
    }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()> {
        unsupported()
    }
}
