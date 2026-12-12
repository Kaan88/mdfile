//! Spike S3, the platform-free part: what a drop target and a drag source decide, as plain
//! numbers and bytes, so it is tested on any system (`cargo test`). The Win32 and toolkit code
//! that calls it is in the binary (`main.rs`, Windows only).
//!
//! - [`rows`]: the list of rows and the hit test from a point.
//! - [`effect`]: the drop effect from the keys held and what the source allows.
//! - [`drag`]: the drop target's state across `DragEnter`, `DragOver`, `DragLeave` and `Drop`,
//!   and which rows need a repaint after each.
//! - [`source`]: the drag source's threshold: press, move past it, start.
//! - [`hdrop`]: the `CF_HDROP` bytes (`DROPFILES` and the names), built and read back.
//! - [`coords`]: device px to logical px.

pub mod coords;
pub mod drag;
pub mod effect;
pub mod hdrop;
pub mod rows;
pub mod source;
