//! Integration tests that run the real `mdfile` binary and validate its emitted startup trace
//! against the PLAN §1 pre-first-frame allowlist and error handling.

use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mdfile_core::trace::{ALLOWED_BEFORE_FIRST_FRAME, FIRST_FRAME, parse_json};

const TIMEOUT: Duration = Duration::from_secs(15);

fn run_mdfile_with_timeout(args: &[&std::ffi::OsStr]) -> Output {
    let exe = env!("CARGO_BIN_EXE_mdfile");
    let mut child = Command::new(exe)
        .env("MDSHARED_BACKGROUND", "1")
        .env("MDFILE_NO_STATE", "1")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to launch {exe}: {e}"));

    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait().expect("poll child status") {
            Some(_) => return child.wait_with_output().expect("collect child output"),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let output = child.wait_with_output().ok();
                panic!(
                    "mdfile did not exit within {}s; stderr={:?}",
                    TIMEOUT.as_secs(),
                    output.map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
                );
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

#[test]
fn real_binary_emits_valid_startup_trace_before_first_frame() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let trace_path = std::env::temp_dir().join(format!(
        "mdfile-startup-trace-{}-{unique}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&trace_path);

    let output = run_mdfile_with_timeout(&[
        "--startup-trace-file".as_ref(),
        trace_path.as_os_str(),
        "--exit-after-first-frame".as_ref(),
    ]);

    let raw = std::fs::read_to_string(&trace_path);
    let _ = std::fs::remove_file(&trace_path);

    assert!(
        output.status.success(),
        "mdfile exited with {}; stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let json = raw.expect("mdfile did not write startup trace file");

    // Parse with serde_json to verify strict RFC 8259 JSON structure.
    let value: serde_json::Value =
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("invalid JSON {json:?}: {e}"));
    let marks = value["marks"]
        .as_array()
        .unwrap_or_else(|| panic!("missing marks array in {json}"));
    let first_frame_entry = marks
        .iter()
        .find(|m| m["stage"].as_str() == Some(FIRST_FRAME))
        .unwrap_or_else(|| panic!("missing {FIRST_FRAME} mark in {json}"));
    let first_frame_ms = first_frame_entry["ms"]
        .as_f64()
        .unwrap_or_else(|| panic!("missing numeric ms on {FIRST_FRAME} in {json}"));
    assert!(
        first_frame_ms.is_finite() && first_frame_ms >= 0.0,
        "invalid first_frame timestamp: {first_frame_ms}"
    );

    // Also validate through mdfile-core's trace parser and pre-first-frame allowlist.
    let parsed = parse_json(&json).unwrap_or_else(|e| panic!("parse_json failed on {json:?}: {e}"));
    if let Err(violation) = parsed.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME) {
        panic!("startup trace violated pre-first-frame allowlist: {violation} (raw: {json})");
    }
}

#[test]
fn unwritable_trace_file_exits_nonzero() {
    let dir = std::env::temp_dir();
    let output = run_mdfile_with_timeout(&[
        "--startup-trace-file".as_ref(),
        dir.as_os_str(),
        "--exit-after-first-frame".as_ref(),
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "expected exit code 1 when writing trace to directory {}, got {:?}; stderr={stderr}",
        dir.display(),
        output.status.code()
    );
    assert!(
        stderr.contains("failed to write startup trace"),
        "expected stderr to name the trace-write failure, got: {stderr:?}"
    );
}
