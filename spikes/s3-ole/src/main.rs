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
#[cfg(windows)]
mod defer;
#[cfg(windows)]
mod hooks;
#[cfg(windows)]
mod ole;
#[cfg(windows)]
mod proposed;

#[cfg(windows)]
fn main() {
    app::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "s3-ole runs on Windows only. On this system `cargo test` runs the platform-free logic \
         (rows, effect, drag, source, hdrop, coords)."
    );
}
