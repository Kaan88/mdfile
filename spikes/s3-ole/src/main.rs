//! Spike S3: OLE drag and drop inside the toolkit's loop. Windows only; see README.md.
//!
//! Layout of the Windows code:
//!
//! - `app`: a copy of `app_skeleton` with a list of rows (title row, caption buttons, the rows,
//!   a status line), a drop target's highlight under the pointer, and a drag out of a row.
//! - `defer`: runs a closure from the message pump, outside the host's handlers (a stopgap for
//!   a host entry), so `DoDragDrop` does not run inside winit's event handler.
//! - `hooks`: what the OLE callbacks tell the application, and the "frame now" handle.
//! - `ole`: `OleInitialize`, the `IDropTarget`, the `IDataObject` and `IDropSource`, and the
//!   call to `DoDragDrop`.
//! - `proposed`: **what the host does not have at 745a073**, written as the spike would call it,
//!   each marked PROPOSED, with the stopgap that stands in for it today.

#[cfg(windows)]
mod app;
#[cfg(all(windows, not(feature = "patched-toolkit")))]
mod defer;
#[cfg(windows)]
mod diagnostics;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod hooks;
#[cfg(windows)]
mod ole;
#[cfg(windows)]
mod proposed;

#[cfg(windows)]
fn main() {
    if let Err(e) = diagnostics::start() {
        diagnostics::line(format_args!("s3-ole: cannot open run log: {e}"));
        std::process::exit(1);
    }
    let _instance = match diagnostics::Instance::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => {
            diagnostics::line(format_args!(
                "s3-ole: another spike instance is already running"
            ));
            std::process::exit(2);
        }
        Err(e) => {
            diagnostics::line(format_args!("s3-ole: cannot acquire instance mutex: {e}"));
            std::process::exit(1);
        }
    };
    app::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "s3-ole runs on Windows only. On this system `cargo test` runs the platform-free logic \
         (rows, effect, drag, source, hdrop, coords)."
    );
}
