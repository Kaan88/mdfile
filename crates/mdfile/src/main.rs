#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! mdfile executable entry point.
//!
//! # Known gaps
//! - **COM before first frame:** the pinned `mdshared_ui::host` creates its window with winit's
//!   drag-and-drop enabled, so winit 0.30.13 calls `OleInitialize` during window creation
//!   (`platform_impl/windows/window.rs:1167`) before mdfile's first frame. Resolving this needs
//!   the toolkit host switch to disable winit's drop target (PLAN §6 item 15, M1 task 1b, from S3).

mod app;
mod skin;

use std::path::PathBuf;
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
        opts.trace_output = if v == "1" {
            TraceOutput::Stdout
        } else {
            TraceOutput::File(PathBuf::from(v))
        };
    }

    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--startup-trace" => {
                if it.peek().is_some_and(|next| !next.starts_with('-')) {
                    let path = it.next().expect("peeked path");
                    opts.trace_output = TraceOutput::File(PathBuf::from(path));
                } else {
                    opts.trace_output = TraceOutput::Stdout;
                }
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
    fn startup_trace_arg_supports_file_and_stdout() {
        let now = Instant::now();
        let opts = parse_options(
            [
                "--startup-trace".to_owned(),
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

        let opts = parse_options(
            [
                "--startup-trace".to_owned(),
                "--exit-after-first-frame".to_owned(),
            ],
            None,
            now,
        )
        .expect("valid args");
        assert_eq!(opts.trace_output, TraceOutput::Stdout);
        assert!(opts.exit_after_first_frame);
    }
}
