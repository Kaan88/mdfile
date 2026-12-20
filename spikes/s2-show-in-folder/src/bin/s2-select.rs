#[path = "../../../s1-handler-keys/src/guest_identity.rs"]
mod guest_identity;
#[path = "../pidl_input.rs"]
mod pidl_input;

use pidl_input::Pidl;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{ILFindLastID, SHOpenFolderAndSelectItems};
use windows::core::{HSTRING, Result};

fn main() -> Result<()> {
    let identity = guest_identity::confirm_guest().map_err(|error| {
        eprintln!("{error}");
        windows::core::Error::from_hresult(windows::Win32::Foundation::E_ACCESSDENIED)
    })?;
    eprintln!("{identity}");
    let usage = "usage: s2-select FOLDER FILE [absolute|desktop|ilcreate]";
    let mut args = std::env::args_os().skip(1);
    let folder = HSTRING::from(args.next().expect(usage));
    let file = HSTRING::from(args.next().expect(usage));
    let mode = args.next().map(|s| s.into_string().expect(usage));
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| {
            let parent = Pidl::parse(&folder, mode.as_deref())?;
            let item = Pidl::parse(&file, mode.as_deref())?;
            let selected = if mode.is_none() {
                ILFindLastID(item.0)
            } else {
                item.0
            };
            eprintln!(
                "SHOpenFolderAndSelectItems folder={folder:?} file={file:?} mode={mode:?} flags=0"
            );
            SHOpenFolderAndSelectItems(parent.0, Some(&[selected.cast_const()]), 0)
        })();
        CoUninitialize();
        eprintln!("result={result:?}");
        result
    }
}
