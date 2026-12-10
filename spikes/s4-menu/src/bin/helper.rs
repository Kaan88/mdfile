//! The S4 helper: builds the shell's context menu for paths it is sent, walks it into a tree,
//! fills submenus on demand, invokes by id and shows the native popup as the fallback. Talks
//! `@s4 ` JSON lines on stdin/stdout (s4_menu::protocol). Windows only.

#[cfg(windows)]
fn main() {
    std::process::exit(s4_menu::win::helper::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("helper: Windows only (use fakehelper to try the driver elsewhere)");
    std::process::exit(2);
}
