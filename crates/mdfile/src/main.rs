#![forbid(unsafe_code)]

mod app;
mod skin;

use std::time::Instant;

use mdfile_core::trace::StartupTrace;
use mdshared_ui::host::{self, Config};

use crate::app::{MdfileApp, RunOptions};
use crate::skin::Skin;

fn main() {
    let entered = Instant::now();
    let process_start = mdfile_win::process_start();
    let mut trace = StartupTrace::new(process_start.unwrap_or(entered), process_start.is_some());
    trace.mark("main", entered);

    let mut opts = RunOptions {
        emit_trace: std::env::var_os("MDFILE_STARTUP_TRACE")
            .is_some_and(|v| v != "0" && !v.is_empty()),
        ..RunOptions::default()
    };

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--startup-trace" => opts.emit_trace = true,
            "--exit-after-first-frame" => opts.exit_after_first_frame = true,
            "--seconds" => {
                opts.seconds = args.next().and_then(|s| s.parse().ok());
            }
            _ => {}
        }
    }

    let skin = Skin::look_a();
    let dark = mdshared_ui::platform::system_is_dark();
    let app = MdfileApp::new(skin, dark, trace, opts);

    let config = Config::new("mdfile")
        .size(skin.window_default_w, skin.window_default_h)
        .min_size(skin.window_min_w, skin.window_min_h)
        .app_id("Kaan88.Mdfile")
        .dark(dark)
        .background_from_env();

    if let Err(e) = host::run(config, app) {
        eprintln!("mdfile: {e}");
        std::process::exit(1);
    }
}
