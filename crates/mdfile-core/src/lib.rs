#![forbid(unsafe_code)]

//! Portable, headless core of mdfile.
//!
//! No `unsafe`, no windowing, no Windows types. Everything here is testable without a display.

pub mod address;
pub mod clipboard;
pub mod completion;
pub mod listing;
pub mod location;
pub mod net;
pub mod ops;
pub mod session;
pub mod sidebar;
pub mod state;
pub mod trace;
pub mod treelist;
