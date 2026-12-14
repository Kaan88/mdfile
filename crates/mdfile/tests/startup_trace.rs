//! Integration test that runs the real `mdfile` binary and validates its emitted startup trace
//! against the PLAN §1 pre-first-frame allowlist.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mdfile_core::trace::{ALLOWED_BEFORE_FIRST_FRAME, parse_json};

const TIMEOUT: Duration = Duration::from_secs(15);

#[test]
fn real_binary_emits_valid_startup_trace_before_first_frame() {
    let exe = env!("CARGO_BIN_EXE_mdfile");
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let trace_path = std::env::temp_dir().join(format!(
        "mdfile-startup-trace-{}-{unique}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&trace_path);

    let mut child = Command::new(exe)
        .env("MDSHARED_BACKGROUND", "1")
        .arg("--startup-trace")
        .arg(&trace_path)
        .arg("--exit-after-first-frame")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to launch {exe}: {e}"));

    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait().expect("poll child status") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let output = child.wait_with_output().ok();
                let _ = std::fs::remove_file(&trace_path);
                panic!(
                    "mdfile did not exit within {}s; stderr={:?}",
                    TIMEOUT.as_secs(),
                    output.map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
                );
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };

    let output = child.wait_with_output().expect("collect child output");
    let raw = std::fs::read_to_string(&trace_path);
    let _ = std::fs::remove_file(&trace_path);

    assert!(
        status.success(),
        "mdfile exited with {status}; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json = raw.expect("mdfile did not write startup trace file");
    let parsed = parse_json(&json).unwrap_or_else(|e| panic!("invalid trace json {json:?}: {e}"));

    let first_frame_ms = parsed
        .first_frame_ms()
        .unwrap_or_else(|| panic!("missing first_frame mark in trace: {json}"));
    assert!(
        first_frame_ms.is_finite() && first_frame_ms >= 0.0,
        "invalid first_frame timestamp: {first_frame_ms}"
    );

    if let Err(violation) = parsed.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME) {
        panic!("startup trace violated pre-first-frame allowlist: {violation} (raw: {json})");
    }
}
