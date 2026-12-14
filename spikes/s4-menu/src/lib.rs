//! mdfile spike S4: the shell's context menu read in a helper process, as a tree.
//!
//! Throwaway code (PLAN §9, M0). Everything but `win` is platform-free and tested on Linux;
//! `win` is the Win32 part, compiled only on Windows.

pub mod b64;
pub mod fake;
pub mod fixture;
pub mod pixels;
pub mod protocol;
pub mod report;
pub mod session;
pub mod tree;
pub mod watch;

#[cfg(windows)]
pub mod win;
