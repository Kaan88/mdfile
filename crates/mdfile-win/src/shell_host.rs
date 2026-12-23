//! The helper process: Windows' shell, and whatever extensions it loads, run in a
//! second `mdfile.exe` and never in the one with the window (PLAN §5.2). For now it does
//! one thing, the Recycle Bin; the context menu, icons and Quick access follow.
//!
//! - It is this very program, started with [`ARGUMENT`] by its full path. Nothing is
//!   looked up, and its current folder is Windows' own.
//! - It listens only to the process that started it: over that process's two pipes, and
//!   it checks that both are its parent's ([`protocol`] says what goes over them).
//! - It ends with its parent, however that ends, so that nobody still moves files while
//!   the next mdfile recovers. It also ends after [`IDLE`] without a request.
//! - Its parent ends it when an answer takes too long. What had been asked is then
//!   unknown until somebody looks at the disk.
//!
//! Nothing here runs before the first request, so COM stays out of the start (BRIEF).

// Off Windows only its tests use it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod again;
pub mod protocol;

#[cfg(windows)]
mod client;
#[cfg(windows)]
mod com;
#[cfg(windows)]
pub(crate) mod recycle;
#[cfg(windows)]
mod server;

#[cfg(windows)]
pub use client::ShellHost;

use std::time::Duration;

/// The one argument that makes this program the helper.
pub const ARGUMENT: &str = "--shell-host";

/// How long the helper waits for a request before it ends itself.
pub const IDLE: Duration = Duration::from_secs(5 * 60);

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostFault {
    /// The helper never got the request.
    NotSent(String),
    /// It may have acted on it. `ended`: it is certain to do nothing more.
    Unknown { reason: String, ended: bool },
}

/// Whether these are the helper's arguments: [`ARGUMENT`] and nothing else.
pub fn is_requested(mut arguments: impl Iterator<Item = std::ffi::OsString>) -> bool {
    arguments
        .next()
        .is_some_and(|argument| argument == ARGUMENT)
        && arguments.next().is_none()
}

/// Be the helper until the parent is done with it. What comes back is the exit code.
pub fn serve() -> i32 {
    #[cfg(windows)]
    return server::serve();
    #[cfg(not(windows))]
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_lone_argument_asks_for_the_helper() {
        let asked = |arguments: &[&str]| is_requested(arguments.iter().map(Into::into));
        assert!(asked(&[ARGUMENT]));
        for other in [&[][..], &["C:\\"], &[ARGUMENT, "C:\\"], &["--", ARGUMENT]] {
            assert!(!asked(other), "{other:?}");
        }
    }
}
