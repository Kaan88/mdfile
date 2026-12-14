//! Windows observations on the spike's own windows.

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::Path;
use std::time::{Duration, Instant};

use mdshared_app::backdrop::Backdrop;
use mdshared_ui::platform::{set_backdrop, style_window};
use windows::Win32::Foundation::{HWND, POINT, PROPERTYKEY, RECT};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetClipBox, GetDC,
    GetMonitorInfoW, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MonitorFromPoint, MonitorFromWindow, ReleaseDC, SIMPLEREGION, SRCCOPY,
    SelectObject,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::System::Variant::VT_EMPTY;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    GetCurrentProcessExplicitAppUserModelID, SetCurrentProcessExplicitAppUserModelID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE, GetClientRect, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{GUID, w};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowAttributes};

use super::{Loop, Win};

const APP_ID: &str = "Kaan88.Mdfile.SpikeS6";
// PKEY_AppUserModel_ID from propkey.h.
const APP_ID_KEY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

#[derive(Default)]
pub(super) struct WindowChecks {
    initial_size: PhysicalSize<u32>,
    initial_readback: bool,
    last_size_readback: Option<PhysicalSize<u32>>,
    pub resize_target: Option<PhysicalSize<u32>>,
    pub resized: bool,
    resize_readback: bool,
    dpi_target: Option<f32>,
    pub scale_event: bool,
    dpi_readback: bool,
    after_close: Option<u64>,
    readback_after_close: bool,
    readback_error: Option<String>,
    pub retry_readback_at: Option<Instant>,
}

impl WindowChecks {
    pub fn new(initial_size: PhysicalSize<u32>) -> Self {
        Self {
            initial_size,
            ..Self::default()
        }
    }

    pub fn follow_close(&mut self, frames: u64) {
        self.after_close = Some(frames);
        self.readback_after_close = false;
    }

    pub fn verified_survival(&self) -> bool {
        self.after_close.is_some() && self.readback_after_close
    }

    pub fn check_survival(&self, w: &Win) -> u32 {
        if let Some(at) = self.after_close {
            if self.readback_after_close && w.frames > at {
                eprintln!(
                    "window {} still painted after preceding HWND destruction ({} draw calls with Ok)",
                    w.name,
                    w.frames - at
                );
            } else {
                eprintln!(
                    "error: {} has no matching frame after preceding HWND destruction{}",
                    w.name,
                    self.readback_error
                        .as_ref()
                        .map_or(String::new(), |e| format!(" ({e})"))
                );
                return 1;
            }
        }
        0
    }

    pub fn finish(&self, w: &Win) -> u32 {
        let mut errors = self.check_survival(w);
        if !self.initial_readback || !self.resize_readback || self.readback_error.is_some() {
            eprintln!(
                "error: {} lacks client verification (initial {}, resized {}, readback error {:?})",
                w.name, self.initial_readback, self.resize_readback, self.readback_error
            );
            errors += 1;
        }
        if self.dpi_target.is_some() && !self.dpi_readback {
            eprintln!(
                "error: {} has no matching client readback at the target DPI",
                w.name
            );
            errors += 1;
        }
        errors
    }
}

pub(super) fn verify_after_frame(w: &mut Win, size: PhysicalSize<u32>) {
    let checks = &w.checks;
    let initial = !checks.initial_readback && size == checks.initial_size;
    let resized = !checks.resize_readback && checks.resized && Some(size) == checks.resize_target;
    let dpi = !checks.dpi_readback && checks.scale_event && Some(w.scale) == checks.dpi_target;
    let survived = !checks.readback_after_close && checks.after_close.is_some();
    if !(initial || resized || dpi || survived || checks.last_size_readback != Some(size)) {
        return;
    }

    if let Err(e) = with_client_pixels(w, |_| ()) {
        if w.checks.readback_error.is_none() {
            eprintln!(
                "window {} client readback will retry on redraw: {e}",
                w.name
            );
        }
        w.checks.readback_error = Some(e.to_string());
        // Visibility can change before the next animation tick, even at the initial size.
        w.checks.retry_readback_at = Some(Instant::now() + Duration::from_millis(50));
        return;
    }
    let checks = &mut w.checks;
    checks.readback_error = None;
    checks.retry_readback_at = None;
    checks.initial_readback |= initial;
    checks.resize_readback |= resized;
    checks.dpi_readback |= dpi;
    checks.readback_after_close |= survived;
    checks.last_size_readback = Some(size);
    let stage = match (initial, resized, dpi, survived) {
        (_, _, true, _) => "after DPI transition",
        (_, _, _, true) => "after preceding HWND destruction",
        (_, true, _, _) => "after requested resize",
        (true, _, _, _) => "at initial size",
        _ => "after client size change",
    };
    eprintln!(
        "window {} client pixels verified {stage}: {}x{}, frame {}, visibility confirmed",
        w.name, size.width, size.height, w.frames
    );
}

pub(super) fn hwnd(window: &Window) -> HWND {
    let RawWindowHandle::Win32(handle) = window.window_handle().expect("window handle").as_raw()
    else {
        unreachable!("the Win32 probe runs only on Windows")
    };
    HWND(handle.hwnd.get() as _)
}

pub(super) fn is_window(handle: HWND) -> bool {
    // This was a spike HWND. Query liveness without retaining or changing the window.
    unsafe { IsWindow(Some(handle)).as_bool() }
}

pub(super) fn memory() -> String {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let len = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    counters.cb = len;
    // The extended counters start with the base layout and cb advertises the full buffer.
    let result = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            len,
        )
    };
    match result {
        Ok(()) => format!(
            "private {} KiB | working set {} KiB",
            counters.PrivateUsage / 1024,
            counters.WorkingSetSize / 1024
        ),
        Err(e) => format!("memory unavailable ({e})"),
    }
}

pub(super) fn log_monitors(el: &ActiveEventLoop) {
    let scales: Vec<_> = el.available_monitors().map(|m| m.scale_factor()).collect();
    eprintln!("monitor scale factors: {scales:?}");
}

pub(super) fn attributes(el: &ActiveEventLoop, attrs: WindowAttributes) -> WindowAttributes {
    let attrs = attrs.with_inner_size(LogicalSize::new(260, 136));
    match el.primary_monitor() {
        Some(monitor) => attrs.with_position(monitor.position()),
        None => attrs,
    }
}

fn work_area(monitor: HMONITOR) -> io::Result<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err(io::Error::other("could not query the monitor work area"));
    }
    Ok(info.rcWork)
}

fn contains(outer: RECT, inner: RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

fn resize_target(scale: f64) -> PhysicalSize<u32> {
    LogicalSize::new(278, 150).to_physical(scale)
}

pub(super) fn place(window: &Window, order: u32) -> io::Result<()> {
    let primary = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let work = work_area(primary)?;
    let initial = window.inner_size();
    let outer = window.outer_size();
    let target = resize_target(window.scale_factor());
    // Reserve room for the larger client size, plus the observed native frame and a gap.
    let gap = 12;
    let cell_width = gap + (target.width + outer.width.saturating_sub(initial.width)) as i32;
    let cell_height = gap + (target.height + outer.height.saturating_sub(initial.height)) as i32;
    let cols = (work.right - work.left - gap) / cell_width;
    let rows = (work.bottom - work.top - gap) / cell_height;
    if cols < 1 || rows < 1 || cols * rows < 3 {
        return Err(io::Error::other(
            "read-back unavailable: the primary work area cannot fit all three windows",
        ));
    }
    let order = order as i32;
    window.set_outer_position(PhysicalPosition::new(
        work.left + gap + (order / rows) * cell_width,
        work.top + gap + (order % rows) * cell_height,
    ));
    let mut bounds = RECT::default();
    unsafe { GetWindowRect(hwnd(window), &mut bounds) }.map_err(io::Error::other)?;
    if !contains(work, bounds) {
        return Err(io::Error::other(
            "read-back unavailable: placed window falls outside the primary work area",
        ));
    }
    eprintln!(
        "placed window {} in primary work area {work:?}: {bounds:?}",
        order + 1
    );
    Ok(())
}

pub(super) fn set_app_id() -> windows::core::Result<()> {
    // This only sets an identity on this process. No shortcut or registry entry is needed.
    unsafe { SetCurrentProcessExplicitAppUserModelID(w!("Kaan88.Mdfile.SpikeS6")) }
}

fn process_app_id() -> Result<String, Box<dyn Error>> {
    // The shell returns a task-allocated, null-terminated string.
    unsafe {
        let id = GetCurrentProcessExplicitAppUserModelID()?;
        let value = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        Ok(value?)
    }
}

fn inherits_app_id(hwnd: HWND) -> windows::core::Result<bool> {
    // An empty property means there is no per-window override of the process AppUserModelID.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd)?;
        let mut value = store.GetValue(&APP_ID_KEY)?;
        let inherits = value.Anonymous.Anonymous.vt == VT_EMPTY;
        PropVariantClear(&mut value)?;
        Ok(inherits)
    }
}

fn appearance(order: u32) -> (bool, Backdrop, u32) {
    match order {
        0 => (true, Backdrop::Mica, 2),
        1 => (false, Backdrop::Off, 0),
        _ => (true, Backdrop::Acrylic, 3),
    }
}

pub(super) fn configure(window: &Window, order: u32) -> Result<(), Box<dyn Error>> {
    let handle = hwnd(window);
    let (dark, backdrop, _) = appearance(order);
    style_window(handle.0 as isize, dark);
    let backdrop_ok = set_backdrop(handle.0 as isize, backdrop);
    eprintln!("HWND {handle:?} toolkit set_backdrop({backdrop:?}) returned {backdrop_ok}");
    if !backdrop_ok {
        return Err(io::Error::other("toolkit backdrop call failed").into());
    }
    Ok(())
}

pub(super) fn focus(app: &Loop, when: &str) {
    // Compare against our own handles. No activation is forced and no other HWND is logged.
    let foreground = unsafe { GetForegroundWindow() };
    let active = app.wins.values().find(|w| hwnd(&w.window) == foreground);
    app.log(&format!(
        "{when}: foreground = {}",
        active.map_or("outside S6", |w| w.name)
    ));
}

pub(super) fn resize(app: &mut Loop) {
    for w in app.wins.values_mut() {
        let target = resize_target(f64::from(w.scale));
        w.checks.resize_target = Some(target);
        let _ = w.window.request_inner_size(target);
    }
}

pub(super) fn move_for_dpi(app: &mut Loop, el: &ActiveEventLoop) {
    let monitors: Vec<_> = el.available_monitors().collect();
    for w in app.wins.values_mut() {
        let Some(monitor) = monitors
            .iter()
            .find(|m| m.scale_factor() != f64::from(w.scale))
        else {
            eprintln!(
                "window {} DPI transition NOT RUN: no monitor at a different scale",
                w.name
            );
            continue;
        };
        let origin = monitor.position();
        let size = monitor.size();
        let offset_x = (size.width / 5) as i32;
        let offset_y = (size.height / 5) as i32;
        let stagger = 48 * w.order as i32;
        w.checks.dpi_target = Some(monitor.scale_factor() as f32);
        w.checks.scale_event = false;
        w.window.set_outer_position(PhysicalPosition::new(
            origin.x + offset_x + stagger,
            origin.y + offset_y + stagger,
        ));
    }
}

fn dwm_value(handle: HWND, attribute: DWMWINDOWATTRIBUTE) -> windows::core::Result<u32> {
    let mut value = 0u32;
    // Both probed DWM attributes have a four-byte value.
    unsafe { DwmGetWindowAttribute(handle, attribute, (&mut value as *mut u32).cast(), 4)? };
    Ok(value)
}

pub(super) fn inspect(app: &Loop) -> Result<(), Box<dyn Error>> {
    app.log("three-window sample (before capture)");
    if app.wins.len() != 3
        || app
            .wins
            .values()
            .any(|w| !w.checks.initial_readback || !w.checks.resize_readback)
    {
        return Err(io::Error::other(
            "expected three windows with initial and resized client readback",
        )
        .into());
    }
    let mut wins: Vec<_> = app.wins.values().collect();
    wins.sort_by_key(|w| w.order);
    let app_id = process_app_id()?;
    eprintln!("process AppUserModelID: {app_id}");
    let mut correct = app_id == APP_ID;
    for w in &wins {
        let handle = hwnd(&w.window);
        let dark = dwm_value(handle, DWMWA_USE_IMMERSIVE_DARK_MODE);
        let backdrop = dwm_value(handle, DWMWA_SYSTEMBACKDROP_TYPE);
        let inherits = inherits_app_id(handle);
        let mut pid = 0;
        // The handle comes from a live winit Window owned by this process.
        let (thread, dpi, eligible) = unsafe {
            (
                GetWindowThreadProcessId(handle, Some(&mut pid)),
                GetDpiForWindow(handle),
                IsWindowVisible(handle).as_bool()
                    && GetWindow(handle, GW_OWNER).is_err()
                    && GetWindowLongPtrW(handle, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize == 0,
            )
        };
        eprintln!(
            "window {}: HWND {handle:?}, PID {pid}, UI thread {thread}, DPI {dpi}, dark {dark:?}, backdrop {backdrop:?}, inherits AppUserModelID {inherits:?}, taskbar-eligible {eligible}",
            w.name
        );
        let (want_dark, _, want_backdrop) = appearance(w.order);
        correct &= dark.ok() == Some(u32::from(want_dark))
            && backdrop.ok() == Some(want_backdrop)
            && inherits.ok() == Some(true)
            && pid == std::process::id()
            && eligible;
    }
    if let Some(path) = &app.screenshot {
        capture(&wins, path)?;
    }
    if !correct {
        return Err(io::Error::other("DWM or taskbar identity/eligibility check failed").into());
    }
    Ok(())
}

struct Capture {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

fn selected_bitmap(object: HGDIOBJ) -> bool {
    // SelectObject returns NULL or HGDI_ERROR on failure.
    !object.0.is_null() && object.0 as isize != -1
}

#[derive(Debug)]
enum ReadbackError {
    Unavailable(String),
    PaintMismatch { pixels: usize, frame: u64 },
}

impl fmt::Display for ReadbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "read-back unavailable: {reason}"),
            Self::PaintMismatch { pixels, frame } => {
                write!(
                    f,
                    "paint mismatch: {pixels} client RGB pixels differ from frame {frame}"
                )
            }
        }
    }
}

impl Error for ReadbackError {}

impl From<io::Error> for ReadbackError {
    fn from(error: io::Error) -> Self {
        Self::Unavailable(error.to_string())
    }
}

impl From<windows::core::Error> for ReadbackError {
    fn from(error: windows::core::Error) -> Self {
        Self::Unavailable(error.to_string())
    }
}

fn overlaps(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn check_visibility(handle: HWND, client: RECT) -> Result<(), ReadbackError> {
    // Check screen geometry and z-order without activating or reading the pixels of other windows.
    unsafe {
        if !IsWindowVisible(handle).as_bool()
            || IsIconic(handle).as_bool()
            || dwm_value(handle, DWMWA_CLOAKED)? != 0
        {
            return Err(
                io::Error::other("the spike window is hidden, minimized or cloaked").into(),
            );
        }
        let mut origin = POINT::default();
        if !ClientToScreen(handle, &mut origin).as_bool() {
            return Err(io::Error::other("could not locate the spike client on screen").into());
        }
        let screen_client = RECT {
            left: origin.x,
            top: origin.y,
            right: origin.x + client.right,
            bottom: origin.y + client.bottom,
        };
        let work = work_area(MonitorFromWindow(handle, MONITOR_DEFAULTTONULL))?;
        let mut bounds = RECT::default();
        GetWindowRect(handle, &mut bounds)?;
        if !contains(work, bounds) || !contains(work, screen_client) {
            return Err(
                io::Error::other("the spike window is outside its monitor work area").into(),
            );
        }
        let mut above = handle;
        // The desktop can change during traversal. Bound the walk even if a window is recycled.
        for _ in 0..512 {
            let Ok(next) = GetWindow(above, GW_HWNDPREV) else {
                return Ok(());
            };
            above = next;
            if !IsWindowVisible(above).as_bool()
                || IsIconic(above).as_bool()
                || dwm_value(above, DWMWA_CLOAKED).is_ok_and(|flags| flags != 0)
            {
                continue;
            }
            let mut cover = RECT::default();
            if GetWindowRect(above, &mut cover).is_ok() && overlaps(cover, screen_client) {
                return Err(
                    io::Error::other("a higher visible window overlaps the spike client").into(),
                );
            }
        }
        Err(io::Error::other("could not establish the spike window's z-order").into())
    }
}

fn with_client_pixels<T>(w: &Win, read: impl FnOnce(&[u8]) -> T) -> Result<T, ReadbackError> {
    let handle = hwnd(&w.window);
    let mut rect = RECT::default();
    // GetClientRect supplies physical pixels for this DPI-aware window.
    unsafe { GetClientRect(handle, &mut rect)? };
    let (width, height) = (rect.right, rect.bottom);
    if width <= 0 || height <= 0 || (width as u32, height as u32) != (w.bmp.width, w.bmp.height) {
        return Err(io::Error::other("native client dimensions differ from the frame").into());
    }
    check_visibility(handle, rect)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // Read the spike HWND's own GDI client DC. Keep the DIB alive through the copy, flush and
    // verification, and never export a sample whose pixels differ from the rendered frame.
    unsafe {
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let bitmap = HGDIOBJ(bmp.0);
        let target = CreateCompatibleDC(None);
        if target.0.is_null() {
            let _ = DeleteObject(bitmap);
            return Err(io::Error::other("CreateCompatibleDC failed").into());
        }
        let old = SelectObject(target, bitmap);
        let result = (|| -> Result<T, ReadbackError> {
            if !selected_bitmap(old) || bits.is_null() {
                return Err(io::Error::other("could not select the readback DIB").into());
            }
            let source = GetDC(Some(handle));
            if source.0.is_null() {
                return Err(io::Error::other("GetDC failed for the spike HWND").into());
            }
            let mut clip = RECT::default();
            if GetClipBox(source, &mut clip) != SIMPLEREGION || !contains(clip, rect) {
                let _ = ReleaseDC(Some(handle), source);
                return Err(
                    io::Error::other("the GDI clip does not cover the entire client").into(),
                );
            }
            let copy = BitBlt(target, 0, 0, width, height, Some(source), 0, 0, SRCCOPY);
            let flushed = GdiFlush().as_bool();
            let released = ReleaseDC(Some(handle), source);
            copy?;
            if !flushed || released != 1 {
                return Err(io::Error::other(
                    "could not flush the GDI copy or release the client DC",
                )
                .into());
            }
            let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), w.bmp.pixels.len());
            let mismatches = pixels
                .chunks_exact(4)
                .zip(w.bmp.pixels.chunks_exact(4))
                .filter(|(actual, expected)| actual[..3] != expected[..3])
                .count();
            if mismatches != 0 {
                check_visibility(handle, rect)?;
                return Err(ReadbackError::PaintMismatch {
                    pixels: mismatches,
                    frame: w.frames,
                });
            }
            Ok(read(pixels))
        })();

        let restored = !selected_bitmap(old) || selected_bitmap(SelectObject(target, old));
        // Deleting the DC also deselects the DIB if restoring the original bitmap failed.
        let deleted_dc = DeleteDC(target).as_bool();
        let deleted_bitmap = DeleteObject(bitmap).as_bool();
        let captured = result?;
        if !(restored && deleted_dc && deleted_bitmap) {
            return Err(
                io::Error::other("could not restore or release the GDI readback objects").into(),
            );
        }
        Ok(captured)
    }
}

fn capture_client(w: &Win) -> Result<Capture, Box<dyn Error>> {
    let rgb = with_client_pixels(w, |pixels| {
        pixels
            .chunks_exact(4)
            .flat_map(|px| [px[2], px[1], px[0]])
            .collect()
    })?;
    let (width, height) = (w.bmp.width as usize, w.bmp.height as usize);
    eprintln!(
        "captured {} ({}x{}) from verified HWND client pixels",
        w.name, width, height
    );
    Ok(Capture { width, height, rgb })
}

fn capture(wins: &[&Win], path: &Path) -> Result<(), Box<dyn Error>> {
    let captures: Vec<_> = wins
        .iter()
        .map(|w| capture_client(w))
        .collect::<Result<_, _>>()?;
    const GAP: usize = 12;
    let width = captures.iter().map(|c| c.width + GAP).sum::<usize>() + GAP;
    let height = captures.iter().map(|c| c.height).max().unwrap() + 2 * GAP;
    let mut image = vec![225; width * height * 3];
    let mut x = GAP;
    for c in captures {
        for (y, row) in c.rgb.chunks_exact(c.width * 3).enumerate() {
            let start = ((y + GAP) * width + x) * 3;
            image[start..start + row.len()].copy_from_slice(row);
        }
        x += c.width + GAP;
    }
    let mut png = png::Encoder::new(
        BufWriter::new(File::create(path)?),
        width as u32,
        height as u32,
    );
    png.set_color(png::ColorType::Rgb);
    let mut writer = png.write_header()?;
    writer.write_image_data(&image)?;
    writer.finish()?;
    Ok(())
}
