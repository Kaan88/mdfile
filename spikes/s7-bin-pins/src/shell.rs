use std::path::PathBuf;
use windows::core::{implement, HRESULT, HSTRING, PCWSTR, Ref, Result};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, FOFX_RECYCLEONDELETE, FOF_NO_UI, SIGDN_FILESYSPATH,
};

#[implement(IFileOperationProgressSink)]
struct DeleteTrace {
    original: PathBuf,
}

impl IFileOperationProgressSink_Impl for DeleteTrace_Impl {
    fn StartOperations(&self) -> Result<()> { Ok(()) }
    fn FinishOperations(&self, result: HRESULT) -> Result<()> {
        println!("finish=0x{:08X}", result.0 as u32);
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
    fn PostDeleteItem(&self, _: u32, item: Ref<IShellItem>, result: HRESULT, new_item: Ref<IShellItem>) -> Result<()> {
        println!("post_delete=0x{:08X} new_item={}", result.0 as u32, new_item.as_ref().is_some());
        // COPYENGINE_S_RECYCLE. A successful permanent deletion must never yield a receipt.
        if result.0 == 0x0027_0008 {
            if let Err(error) = self.capture(item.as_ref(), new_item.as_ref()) {
                eprintln!("ticket_error: {error}");
            }
        }
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> { Ok(()) }
    fn ResetTimer(&self) -> Result<()> { Ok(()) }
    fn PauseTimer(&self) -> Result<()> { Ok(()) }
    fn ResumeTimer(&self) -> Result<()> { Ok(()) }
}

impl DeleteTrace {
    fn capture(&self, item: Option<&IShellItem>, recycled: Option<&IShellItem>) -> crate::Result<()> {
        let original = filesystem_path(item.ok_or("shell omitted the callback source item")?)?;
        if !crate::local::same(&original, &self.original) {
            return Err("callback source is not the submitted fixture".into());
        }
        let recycled = filesystem_path(recycled.ok_or("shell did not return the recycled item")?)?;
        crate::ticket::from_callback(&self.original, &recycled)
    }
}

fn filesystem_path(item: &IShellItem) -> crate::Result<PathBuf> {
    let pointer = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
    let path = unsafe { pointer.to_string() };
    unsafe { CoTaskMemFree(Some(pointer.0.cast())) };
    Ok(PathBuf::from(path?))
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(crate) fn recycle(path: &std::path::Path) -> crate::Result<()> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _apartment = Apartment;
    let operation: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)? };
    let item: IShellItem = unsafe {
        SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)
    }.map_err(|e| format!("SHCreateItemFromParsingName: {e}"))?;
    let sink: IFileOperationProgressSink = DeleteTrace { original: path.to_owned() }.into();

    unsafe {
        operation.SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_NO_UI)?;
        let cookie = operation.Advise(&sink)?;
        operation.DeleteItem(&item, None::<&IFileOperationProgressSink>)?;
        let result = operation.PerformOperations();
        let perform = result.as_ref().map(|_| "success".to_owned())
            .unwrap_or_else(|error| format!("0x{:08X}", error.code().0 as u32));
        println!("perform={perform} aborted={}", operation.GetAnyOperationsAborted()?.as_bool());
        operation.Unadvise(cookie)?;
        result?;
    }
    Ok(())
}
