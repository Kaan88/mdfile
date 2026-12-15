//! Integration tests that run the real `mdfile` binary and validate its emitted startup trace
//! against the PLAN §1 pre-first-frame allowlist and error handling.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mdfile_core::trace::{ALLOWED_BEFORE_FIRST_FRAME, FIRST_FRAME, parse_json};

const TIMEOUT: Duration = Duration::from_secs(15);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mdfile-start-{}-{unique}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for name in ["profile", "local", "roaming"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        Self(dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run_mdfile_with_timeout(root: &Path, state: bool, args: &[&std::ffi::OsStr]) -> Output {
    let exe = env!("CARGO_BIN_EXE_mdfile");
    let mut command = Command::new(exe);
    if state {
        command.env_remove("MDFILE_NO_STATE");
    } else {
        command.env("MDFILE_NO_STATE", "1");
    }
    let mut child = command
        .current_dir(root)
        .env("LOCALAPPDATA", root.join("local"))
        .env("APPDATA", root.join("roaming"))
        .env("USERPROFILE", root.join("profile"))
        .env("HOME", root.join("profile"))
        .env("XDG_DATA_HOME", root.join("local"))
        .env("MDFILE_SESSION_TRACE", "1")
        .env_remove("MDFILE_STARTUP_TRACE")
        .env("MDSHARED_BACKGROUND", "1")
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
    let fixture = Fixture::new();
    let trace_path = fixture.0.join("trace.json");

    let output = run_mdfile_with_timeout(
        &fixture.0,
        true,
        &[
            "--startup-trace-file".as_ref(),
            trace_path.as_os_str(),
            "--exit-after-first-frame".as_ref(),
        ],
    );

    let raw = std::fs::read_to_string(&trace_path);
    assert!(!fixture.0.join("local/mdfile").exists());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("mdfile: ready"));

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
    assert!(parsed.marks.iter().any(|(stage, _)| stage == "settings"));
    if let Err(violation) = parsed.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME) {
        panic!("startup trace violated pre-first-frame allowlist: {violation} (raw: {json})");
    }
}

#[test]
fn unwritable_trace_file_exits_nonzero() {
    let fixture = Fixture::new();
    let dir = &fixture.0;
    let output = run_mdfile_with_timeout(
        dir,
        false,
        &[
            "--startup-trace-file".as_ref(),
            dir.as_os_str(),
            "--exit-after-first-frame".as_ref(),
        ],
    );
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

#[cfg(windows)]
#[test]
fn window_restores_installed_sort_and_honors_explicit_folder_and_no_state() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let folder = root.join("saved %literal%");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("a.txt"), b"a").unwrap();
    fs::write(folder.join("z.txt"), b"larger").unwrap();
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("override.txt"), b"cli").unwrap();
    let profile = root.join("profile");
    fs::write(profile.join("default.txt"), b"default").unwrap();
    let settings = root.join("local/mdfile/settings.ini");
    let lock = settings.with_file_name("settings.ini.lock");
    let run = |state, arg: Option<&Path>| {
        let mut args = vec!["--seconds".as_ref(), "1".as_ref()];
        if let Some(path) = arg {
            args.push(path.as_os_str());
        }
        let output = run_mdfile_with_timeout(root, state, &args);
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{log}");
        assert!(
            !log.contains("session disabled") && !log.contains("not confirmed"),
            "{log}"
        );
        eprint!("{log}");
        log
    };
    let log = run(true, Some(&folder));
    assert!(
        log.contains("sort=Name descending=false rows=2 first=Some(\"a.txt\")"),
        "{log}"
    );
    let saved = fs::read_to_string(&settings).unwrap();
    assert!(saved.contains(&format!("folder={}\n", folder.display())));
    let place = saved
        .lines()
        .find_map(|s| s.strip_prefix("placement="))
        .unwrap();
    // Keep the actual monitor identity and DPI, but give the window bounds
    // distinct from the default. Seed whole physical pixels for a stable
    // round trip even on a fractional-scale monitor.
    let mut seeded = mdshared_ui::window_state::WindowState::from_setting(place).unwrap();
    let scale = seeded.scale;
    let snap = |v: f32| (v * scale).round() / scale;
    let expected = [64., 64., 768., 480.].map(snap);
    assert!((seeded.rect.w - expected[2]).abs() > 1.);
    seeded.rect = mdshared_ui::gfx::Rect::new(expected[0], expected[1], expected[2], expected[3]);
    seeded.maximized = false;
    let sorted = saved
        .replace("sort=name:asc", "sort=size:desc")
        .replace(place, &seeded.to_setting());
    fs::write(&settings, &sorted).unwrap();
    fs::remove_file(&lock).unwrap();

    let log = run(true, None);
    // Measured from the presented window, independent of settings contents.
    let observed: Vec<f32> = log
        .lines()
        .find_map(|s| s.strip_prefix("mdfile: bounds "))
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(observed.len(), 4);
    for (actual, wanted) in observed.iter().zip(expected) {
        assert!(
            (actual - wanted).abs() * scale <= 1.,
            "{expected:?} vs {observed:?}"
        );
    }
    assert!(
        log.contains(&format!(
            "folder={} sort=Size descending=true rows=2 first=Some(\"z.txt\")",
            folder.display()
        )),
        "{log}"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), sorted);
    assert!(!lock.exists(), "unchanged restore started a writer");

    // An unreadable Details entry would report an error if its worker ran.
    let widths = settings.with_file_name("details.ini");
    fs::create_dir(&widths).unwrap();
    let log = run(false, None);
    assert!(
        log.contains("default.txt") && !log.contains("column widths"),
        "{log}"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), sorted);
    assert!(!lock.exists());
    fs::remove_dir(widths).unwrap();

    let log = run(true, Some(&other));
    assert!(
        log.contains("sort=Name descending=false rows=1 first=Some(\"override.txt\")"),
        "{log}"
    );
    assert!(
        fs::read_to_string(settings)
            .unwrap()
            .contains(&format!("folder={}\n", other.display()))
    );
}
