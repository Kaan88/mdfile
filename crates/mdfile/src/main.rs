#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! mdfile executable entry point.
//!
//! The host's drop target is disabled before window creation (M1 task 1b).

mod app;
mod details;
mod gridview;
mod icons;
#[cfg(feature = "measure-m1")]
mod measure;
mod navigation;
mod pathbar;
mod session;
mod sidebar;
mod skin;
mod tabstrip;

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
    args: impl IntoIterator<Item = std::ffi::OsString>,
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
        match arg.to_str().unwrap_or_default() {
            "--measure-m1" => return Err("requires the dedicated measure-m1 invocation".into()),
            "--startup-trace" => {
                opts.trace_output = TraceOutput::Stdout;
            }
            "--startup-trace-file" => {
                let path = it
                    .next()
                    .filter(|s| !s.is_empty() && !s.as_encoded_bytes().starts_with(b"--"))
                    .ok_or_else(|| "--startup-trace-file requires a path".to_owned())?;
                opts.trace_output = TraceOutput::File(PathBuf::from(path));
            }
            "--exit-after-first-frame" => opts.exit_after_first_frame = true,
            "--seconds" => {
                opts.seconds = Some(parse_seconds(
                    it.next().and_then(|s| s.into_string().ok()),
                    now,
                )?);
            }
            "--" => {
                if opts.start_folder.is_some() {
                    return Err("expected only one start folder".into());
                }
                opts.start_folder = Some(
                    it.next()
                        .filter(|s| !s.is_empty())
                        .ok_or("expected a folder after --")?
                        .into(),
                );
                if it.next().is_some() {
                    return Err("expected only one start folder".into());
                }
                break;
            }
            _ if arg.is_empty() => return Err("expected a nonempty start folder".into()),
            _ if !arg.as_encoded_bytes().starts_with(b"--") => {
                if opts.start_folder.is_some() {
                    return Err("expected only one start folder".into());
                }
                opts.start_folder = Some(arg.into())
            }
            _ => return Err(format!("unknown option: {}", arg.to_string_lossy())),
        }
    }
    Ok(opts)
}

fn options(entered: Instant, _origin: Option<Instant>) -> Result<RunOptions, String> {
    let args = std::env::args_os().skip(1);
    let trace = std::env::var_os("MDFILE_STARTUP_TRACE");
    #[cfg(feature = "measure-m1")]
    if let Some(request) = std::env::var_os("MDFILE_M1_REQUEST") {
        if trace.is_some() || std::env::var_os("MDFILE_SESSION_TRACE").is_some() {
            return Err("conflicting trace options".into());
        }
        let session = measure::Session::parse(
            &args.collect::<Vec<_>>(),
            request.to_str().ok_or("invalid request encoding")?,
            _origin.ok_or("missing process creation clock")?,
        )?;
        return Ok(RunOptions {
            start_folder: Some(session.fixture()),
            measurement: Some(Box::new(session)),
            ..Default::default()
        });
    }
    parse_options(args, trace, entered)
}

fn main() {
    let entered = Instant::now();
    // The helper process: no window, no settings, nothing else of this program.
    if mdfile_win::shell_host::is_requested(std::env::args_os().skip(1)) {
        std::process::exit(mdfile_win::shell_host::serve());
    }
    let process_start = mdfile_win::process_start();
    let mut trace = StartupTrace::new(process_start.unwrap_or(entered), process_start.is_some());
    trace.mark("main", entered);

    let opts = match options(entered, process_start) {
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("mdfile: {e}");
            std::process::exit(2);
        }
    };

    let skin = Skin::look_a();
    let measuring = opts.measuring();
    // The Windows theme helper reads HKCU rather than the redirected profile.
    let dark = !measuring && mdshared_ui::platform::system_is_dark();
    let initial_exit_code = i32::from(measuring || opts.trace_output != TraceOutput::None);
    let exit_code = Arc::new(AtomicI32::new(initial_exit_code));
    let mut app = MdfileApp::new(skin, dark, trace, opts, Arc::clone(&exit_code));
    let store = (!measuring).then(mdfile_core::sidebar::SidebarStore::local);
    if let Some(store) = &store {
        app.load_sidebar(store.clone());
    }

    let config = Config::new("mdfile")
        .winit_drop_target(false)
        .size(skin.window_default_w, skin.window_default_h)
        .min_size(skin.window_min_w, skin.window_min_h)
        .app_id("Kaan88.Mdfile")
        .dark(dark)
        .background_from_env();
    let config = if measuring {
        config.background(true)
    } else {
        config
    };

    let result = host::run(config, app);
    if let Some(store) = store {
        store.finish();
    }
    if let Err(e) = result {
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
    fn ordinary_cli_cannot_enable_measurement_or_consume_it_as_a_trace_path() {
        for args in [
            vec!["--measure-m1", "--", "fixture"],
            vec!["--startup-trace-file", "--measure-m1"],
            vec!["--seconds", "1", "--measure-m1"],
        ] {
            assert!(parse_options(args.into_iter().map(Into::into), None, Instant::now()).is_err());
        }
        let literal =
            parse_options(["--".into(), "--measure-m1".into()], None, Instant::now()).unwrap();
        assert!(!literal.measuring());
        assert_eq!(literal.start_folder, Some("--measure-m1".into()));
    }

    #[test]
    fn recheck_rejects_unknown_flags_and_empty_paths() {
        let now = Instant::now();
        for arg in ["--statup-trace", ""] {
            assert!(parse_options([arg.into()], None, now).is_err());
        }
        assert!(parse_options(["--".into(), "".into()], None, now).is_err());
        assert!(parse_options([], None, now).unwrap().start_folder.is_none());
    }

    #[test]
    fn review_rejects_ambiguous_start_folders() {
        for args in [vec!["a", "b"], vec!["a", "--", "b"], vec!["--", "a", "b"]] {
            assert!(parse_options(args.into_iter().map(Into::into), None, Instant::now()).is_err());
        }
        assert_eq!(
            parse_options(["--".into(), "--literal".into()], None, Instant::now())
                .unwrap()
                .start_folder,
            Some("--literal".into())
        );
    }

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
                "--startup-trace-file".into(),
                "trace.json".into(),
                "--exit-after-first-frame".into(),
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
        assert!(parse_options(["--startup-trace-file".into()], None, now).is_err());
        assert!(
            parse_options(
                [
                    "--startup-trace-file".into(),
                    "--exit-after-first-frame".into(),
                ],
                None,
                now,
            )
            .is_err()
        );

        // Bare --startup-trace writes to stdout and never consumes a following positional arg.
        let opts = parse_options(["--startup-trace".into(), "notes.txt".into()], None, now)
            .expect("valid args");
        assert_eq!(opts.trace_output, TraceOutput::Stdout);
        assert_eq!(opts.start_folder, Some("notes.txt".into()));

        // MDFILE_STARTUP_TRACE is strictly boolean (never treated as a file path).
        let opts =
            parse_options([], Some(std::ffi::OsString::from("true")), now).expect("valid env");
        assert_eq!(opts.trace_output, TraceOutput::Stdout);

        let opts = parse_options([], Some(std::ffi::OsString::from("0")), now).expect("valid env");
        assert_eq!(opts.trace_output, TraceOutput::None);
    }
}
