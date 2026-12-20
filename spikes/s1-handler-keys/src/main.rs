#![windows_subsystem = "windows"]

mod guest_identity;

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IServiceProvider,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Environment::GetCommandLineW;
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellWindows, SBSP_ABSOLUTE, SBSP_NEWBROWSER, SBSP_SAMEBROWSER,
    SHParseDisplayName, SID_STopLevelBrowser, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{HSTRING, Interface};

const BIN: &str = "shell:RecycleBinFolder";
const CONTROL_PANEL: &str = "shell:ControlPanelFolder";

fn parent() -> Option<(u32, String)> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut processes = Vec::new();
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more.is_ok() {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(260);
            processes.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..len]),
            ));
            more = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
        let pid = processes.iter().find(|p| p.0 == std::process::id())?.1;
        let exe = processes.into_iter().find(|p| p.0 == pid).map(|p| p.2);
        Some((pid, exe.unwrap_or_default()))
    }
}

fn log(path: &PathBuf, message: &str) -> io::Result<()> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let line = format!(
        "{}.{:03}Z pid={} {message}\r\n",
        time.as_secs(),
        time.subsec_millis(),
        std::process::id()
    );
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn browse_in_explorer(target: &str, existing: bool) -> windows::core::Result<()> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let (dispatch, mode) = if existing {
            // The guest experiment closes other Explorer windows before opening its fixture.
            let mut index = VARIANT::default();
            index.Anonymous.Anonymous = ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                Anonymous: VARIANT_0_0_0 { lVal: 0 },
                ..Default::default()
            });
            (windows.Item(&index)?, SBSP_SAMEBROWSER)
        } else {
            let mut hwnd = 0;
            (
                windows.FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?,
                SBSP_NEWBROWSER,
            )
        };
        let services: IServiceProvider = dispatch.cast()?;
        let browser: IShellBrowser = services.QueryService(&SID_STopLevelBrowser)?;
        let mut pidl = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(target), None, &mut pidl, 0, None)?;
        let result = browser.BrowseObject(pidl, SBSP_ABSOLUTE | mode);
        CoTaskMemFree(Some(pidl.cast()));
        result
    }
}

fn main() -> io::Result<()> {
    let identity = guest_identity::confirm_guest()?;
    let log_path = std::env::current_exe()?.with_file_name("s1-launch.log");
    log(&log_path, identity)?;
    let raw = unsafe { GetCommandLineW().to_string() };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    log(
        &log_path,
        &format!("launch parent={:?} raw={raw:?} args={args:?}", parent()),
    )?;

    let [mode, target] = args.as_slice() else {
        return Ok(());
    };
    let existing = mode == "--same-window";
    if mode != "--open" && !existing {
        return Ok(());
    }
    let target = match target.to_str() {
        Some(t)
            if t.eq_ignore_ascii_case(CONTROL_PANEL)
                || t.eq_ignore_ascii_case("::{26EE0668-A00A-44D7-9371-BEB064C98683}")
                || t.eq_ignore_ascii_case(r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\0")
                || t.eq_ignore_ascii_case("::{21EC2020-3AEA-1069-A2DD-08002B30309D}") =>
        {
            CONTROL_PANEL
        }
        Some(t)
            if t.eq_ignore_ascii_case(BIN)
                || t.eq_ignore_ascii_case("::{645FF040-5081-101B-9F08-00AA002F954E}") =>
        {
            BIN
        }
        _ => return Ok(()),
    };

    // An exclusive, process-independent marker stops a recursive launch from forwarding again.
    let guard = log_path.with_file_name(if target == BIN {
        "bin.busy"
    } else {
        "panel.busy"
    });
    let handle = match OpenOptions::new().write(true).create_new(true).open(&guard) {
        Ok(handle) => handle,
        Err(err) => return log(&log_path, &format!("pass guard {target}: {err}")),
    };
    let result = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .and_then(|()| {
                let result = browse_in_explorer(target, existing);
                CoUninitialize();
                result
            })
    };
    let recorded = log(
        &log_path,
        &format!("pass {target} existing={existing}: {result:?}"),
    );
    // Keep the guard through the dispatch observation interval.
    std::thread::sleep(std::time::Duration::from_secs(5));
    drop(handle);
    std::fs::remove_file(guard)?;
    recorded
}
