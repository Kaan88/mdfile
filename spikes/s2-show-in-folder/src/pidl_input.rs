use std::ptr::null_mut;
use windows::Win32::Foundation::{E_INVALIDARG, HWND};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{ILCreateFromPathW, SHGetDesktopFolder, SHParseDisplayName};
use windows::core::{Error, HSTRING, Result};

pub struct Pidl(pub *mut ITEMIDLIST);

impl Pidl {
    pub fn parse(path: &HSTRING, mode: Option<&str>) -> Result<Self> {
        let mut ptr = null_mut();
        unsafe {
            match mode {
                Some("ilcreate") => {
                    ptr = ILCreateFromPathW(path);
                    if ptr.is_null() {
                        return Err(Error::from_hresult(E_INVALIDARG));
                    }
                }
                Some("desktop") => SHGetDesktopFolder()?.ParseDisplayName(
                    HWND::default(),
                    None,
                    path,
                    None,
                    &mut ptr,
                    null_mut(),
                )?,
                Some("absolute") | None => SHParseDisplayName(path, None, &mut ptr, 0, None)?,
                Some(_) => return Err(Error::from_hresult(E_INVALIDARG)),
            }
        }
        Ok(Self(ptr))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}
