#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! mdfile executable entry point.
//!
//! # Known gaps
//! - **OLE before first frame:** the pinned `mdshared_ui::host` creates its window with winit's
//!   drag-and-drop enabled, so winit 0.30.13 calls `OleInitialize` during window creation
//!   (`platform_impl/windows/window.rs:1167`) before mdfile's first frame. Resolving this needs
//!   the toolkit host switch to disable winit's drop target (PLAN §6 item 15, M1 task 1b, from S3).
//!   winit's plain `CoInitializeEx` for the taskbar button stays and is accepted (PLAN §1).

mod app;
mod pathbar;
mod skin;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use mdfile_core::trace::StartupTrace;
use mdshared_ui::host::{self, Config};

use crate::app::{MdfileApp, RunOptions, TraceOutput};
use crate::skin::Skin;

fn parse_seconds(raw: Option<String>, now: Instant) -> Result<u64, String> {
    let val = raw.ok_or_else(|| "--seconds requires a value".to_owned())?;
    let secs: u64 = val
        .parse()
        .map_err(|_| format!("--seconds requires a non-negative integer, got {val:?}"))?;
    if now.checked_add(Duration::from_secs(secs)).is_none() {
        return Err(format!("--seconds value is too large to represent: {secs}"));
    }
    Ok(secs)
}

fn parse_options(
    args: impl IntoIterator<Item = String>,
    env_trace: Option<std::ffi::OsString>,
    now: Instant,
) -> Result<RunOptions, String> {
    let mut opts = RunOptions::default();
    if let Some(v) = env_trace
        && v != "0"
        && !v.is_empty()
    {
        opts.trace_output = TraceOutput::Stdout;
    }

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--startup-trace" => {
                opts.trace_output = TraceOutput::Stdout;
            }
            "--startup-trace-file" => {
                let path = it
                    .next()
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or_else(|| "--startup-trace-file requires a path".to_owned())?;
                opts.trace_output = TraceOutput::File(PathBuf::from(path));
            }
            "--exit-after-first-frame" => opts.exit_after_first_frame = true,
            "--seconds" => {
                opts.seconds = Some(parse_seconds(it.next(), now)?);
            }
            _ => {}
        }
    }
    Ok(opts)
}

fn main() {
    let entered = Instant::now();
    let process_start = mdfile_win::process_start();
    let mut trace = StartupTrace::new(process_start.unwrap_or(entered), process_start.is_some());
    trace.mark("main", entered);

    let opts = match parse_options(
        std::env::args().skip(1),
        std::env::var_os("MDFILE_STARTUP_TRACE"),
        entered,
    ) {
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("mdfile: {e}");
            std::process::exit(2);
        }
    };

    let skin = Skin::look_a();
    let dark = mdshared_ui::platform::system_is_dark();
    let initial_exit_code = i32::from(opts.trace_output != TraceOutput::None);
    let exit_code = Arc::new(AtomicI32::new(initial_exit_code));
    let app = MdfileApp::new(skin, dark, trace, opts, Arc::clone(&exit_code));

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
    let code = exit_code.load(Ordering::SeqCst);
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_rejects_unrepresentable_duration() {
        let now = Instant::now();
        assert!(parse_seconds(Some(u64::MAX.to_string()), now).is_err());
        assert!(parse_seconds(None, now).is_err());
        assert!(parse_seconds(Some("abc".to_owned()), now).is_err());
        assert_eq!(parse_seconds(Some("5".to_owned()), now), Ok(5));
    }

    #[test]
    fn startup_trace_flags_and_env_do_not_consume_unrelated_args() {
        let now = Instant::now();

        // Explicit --startup-trace-file writes to the given path.
        let opts = parse_options(
            [
                "--startup-trace-file".to_owned(),
                "trace.json".to_owned(),
                "--exit-after-first-frame".to_owned(),
            ],
            None,
            now,
        )
        .expect("valid args");
        assert_eq!(
            opts.trace_output,
            TraceOutput::File(PathBuf::from("trace.json"))
        );
        assert!(opts.exit_after_first_frame);

        // Missing path or another flag after --startup-trace-file is rejected.
        assert!(parse_options(["--startup-trace-file".to_owned()], None, now).is_err());
        assert!(
            parse_options(
                [
                    "--startup-trace-file".to_owned(),
                    "--exit-after-first-frame".to_owned(),
                ],
                None,
                now,
            )
            .is_err()
        );

        // Bare --startup-trace writes to stdout and never consumes a following positional arg.
        let opts = parse_options(
            ["--startup-trace".to_owned(), "notes.txt".to_owned()],
            None,
            now,
        )
        .expect("valid args");
        assert_eq!(opts.trace_output, TraceOutput::Stdout);

        // MDFILE_STARTUP_TRACE is strictly boolean (never treated as a file path).
        let opts =
            parse_options([], Some(std::ffi::OsString::from("true")), now).expect("valid env");
        assert_eq!(opts.trace_output, TraceOutput::Stdout);

        let opts = parse_options([], Some(std::ffi::OsString::from("0")), now).expect("valid env");
        assert_eq!(opts.trace_output, TraceOutput::None);
    }
}
