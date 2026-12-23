//! Integration tests that run the real `mdfile` binary and validate its emitted startup trace
//! against the PLAN §1 pre-first-frame allowlist and error handling.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mdfile_core::trace::{ALLOWED_BEFORE_FIRST_FRAME, FIRST_FRAME, parse_json};

const TIMEOUT: Duration = Duration::from_secs(15);

struct Fixture(PathBuf);

impl Fixture {
    fn new(_needs_state: bool) -> Option<Self> {
        let temp = std::env::temp_dir();
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};
            let drive = |path: &Path| match path.components().next() {
                Some(Component::Prefix(p)) if path.is_absolute() => match p.kind() {
                    Prefix::Disk(letter) => Some(letter),
                    _ => None,
                },
                _ => None,
            };
            let system = std::env::var_os("SystemRoot").map(PathBuf::from);
            let Some(letter) = drive(&temp) else {
                eprintln!("Skipping startup window fixture: TEMP must use an ordinary drive path");
                return None;
            };
            if _needs_state && Some(letter) != system.as_deref().and_then(drive) {
                eprintln!(
                    "Skipping startup window fixture: TEMP must be on the Windows system drive"
                );
                return None;
            }
        }
        // Parallel test threads can observe the same Windows clock tick.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = temp.join(format!("mdfile-start-{}-{unique}-{id}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for name in ["profile", "local", "roaming"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        Some(Self(dir))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run_mdfile_with_timeout(root: &Path, state: bool, args: &[&std::ffi::OsStr]) -> Output {
    observe_mdfile(mdfile_command(root, state, args), |_| {})
}

fn mdfile_command(root: &Path, state: bool, args: &[&std::ffi::OsStr]) -> Command {
    let exe = env!("CARGO_BIN_EXE_mdfile");
    let mut command = Command::new(exe);
    if state {
        command.env_remove("MDFILE_NO_STATE");
    } else {
        command.env("MDFILE_NO_STATE", "1");
    }
    command
        .current_dir(root)
        .env("LOCALAPPDATA", root.join("local"))
        .env("APPDATA", root.join("roaming"))
        .env("USERPROFILE", root.join("profile"))
        .env("HOME", root.join("profile"))
        .env("XDG_DATA_HOME", root.join("local"))
        .env("MDFILE_SESSION_TRACE", "1")
        .env_remove("MDFILE_M1_REQUEST")
        .env_remove("MDFILE_STARTUP_TRACE")
        .env("MDSHARED_BACKGROUND", "1")
        .env("MDFILE_SKIP_DISCOVERY", "1")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn observe_mdfile(mut command: Command, mut while_running: impl FnMut(Instant)) -> Output {
    // Only real window lifetimes are exclusive; setup and assertions can overlap.
    static WINDOW: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _window = WINDOW.lock().unwrap_or_else(|error| error.into_inner());
    let launch = Instant::now();
    let mut child = command.spawn().expect("failed to launch mdfile");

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
            None => {
                while_running(launch);
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

#[test]
fn real_binary_emits_valid_startup_trace_before_first_frame() {
    let Some(fixture) = Fixture::new(true) else {
        return;
    };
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
    let Some(fixture) = Fixture::new(false) else {
        return;
    };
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
fn observed_bounds(log: &str) -> [f32; 4] {
    let values = log
        .lines()
        .find_map(|s| s.strip_prefix("mdfile: bounds "))
        .unwrap_or_else(|| panic!("missing presented window bounds: {log}"));
    let mut fields = values.split_whitespace();
    std::array::from_fn(|_| fields.next().unwrap().parse().unwrap())
}

#[cfg(windows)]
fn inset_bounds([x, y, w, h]: [f32; 4], scale: f32) -> Option<[f32; 4]> {
    // Work in physical pixels. Keep the M1 minimum size even when only
    // one axis has space to shrink, e.g. a high-DPI laptop with a taskbar.
    let inset = |span: f32, min: f32| {
        let room = (span * scale).round() - (min * scale).ceil();
        // Keep at most 80 logical pixels above minimum so that even a
        // large work area yields a size distinct from the 1280×800 default.
        (room >= 0.).then(|| ((room - (room / 2.).min(80. * scale)) / 2.).floor() / scale)
    };
    let dx = inset(w, 640.)?;
    let dy = inset(h, 420.)?;
    (dx > 0. || dy > 0.).then_some([x + dx, y + dy, w - 2. * dx, h - 2. * dy])
}

#[cfg(windows)]
#[test]
fn narrow_work_area_can_shrink_on_one_axis_only() {
    assert_eq!(
        inset_bounds([0., 24., 640., 480.], 2.),
        Some([0., 39., 640., 450.])
    );
    assert_eq!(inset_bounds([0., 0., 640., 420.], 2.), None);
}

#[cfg(all(windows, feature = "measure-m1"))]
#[test]
fn initial_placement_is_saved_before_close() {
    use serde_json::json;

    let Some(fixture) = Fixture::new(true) else {
        return;
    };
    // Measurement ignores move/resize events, so only the initial settle can save.
    let folder = fixture.0.join("profile");
    for i in 0..1000 {
        fs::File::create(folder.join(format!("{i}.txt"))).unwrap();
    }
    let root = fixture.0.join("campaign");
    let run = root.join("empty-warm-1000").join("warmup");
    let profile = run.join("profile");
    fs::create_dir_all(&profile).unwrap();
    let baseline = "00000000-0000-4000-8000-000000000001";
    let campaign = "00000000-0000-4000-8000-000000000002";
    let boot = "00000000-0000-4000-8000-000000000003";
    let request = json!({
        "id": "00000000-0000-4000-8000-000000000004", "campaign": campaign,
        "boot": boot, "index": 0, "mode": "warm", "state": "empty",
        "expected": 1000, "fixture": folder,
    });
    let manifest = json!({
        "out": root, "state": "disabled", "campaign": baseline, "fixtures": {"1000": folder},
        "comparison": {"state": "empty", "campaign": campaign},
    });
    let marker = json!({"campaign": baseline, "boot": boot});
    fs::write(root.join("campaign.json"), manifest.to_string()).unwrap();
    fs::write(root.join(format!("boot-{boot}.json")), marker.to_string()).unwrap();
    fs::write(run.join("request.json"), request.to_string()).unwrap();
    fs::write(run.join("log.txt"), []).unwrap();
    let mut command = mdfile_command(
        &run,
        true,
        &["--measure-m1".as_ref(), "--".as_ref(), folder.as_os_str()],
    );
    command
        .env("LOCALAPPDATA", &profile)
        .env("APPDATA", &profile)
        .env("XDG_DATA_HOME", &profile)
        .env_remove("MDFILE_SESSION_TRACE")
        .env("MDFILE_M1_REQUEST", request.to_string());

    let settings = profile.join("mdfile/settings.ini");
    let mut saved = false;
    let output = observe_mdfile(command, |launch| {
        // Warm runs stay open for at least 3.5 s. Exclude shutdown writes.
        if !saved && let Ok(text) = fs::read_to_string(&settings) {
            saved = launch.elapsed() < Duration::from_secs(3)
                && text
                    .lines()
                    .find_map(|s| s.strip_prefix("placement="))
                    .and_then(mdshared_ui::window_state::WindowState::from_setting)
                    .is_some();
        }
    });
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    assert!(saved, "no valid placement before close; stderr={log}");
}

#[cfg(windows)]
#[test]
fn cli_preserves_trailing_nbsp_when_plain_sibling_exists() {
    use mdfile_core::session::TabSession;
    let Some(fixture) = Fixture::new(true) else {
        return;
    };
    let root = &fixture.0;
    let settings = root.join("local/mdfile/settings.ini");
    let plain = root.join("folder%TEMP%");
    let nbsp = root.join("folder%TEMP%\u{a0}");
    for (path, marker) in [(&plain, "plain.txt"), (&nbsp, "nbsp.txt")] {
        fs::create_dir(path).unwrap();
        fs::write(path.join(marker), []).unwrap();
    }
    for (index, path, marker) in [(0, &nbsp, "nbsp.txt"), (1, &plain, "plain.txt")] {
        let output = run_mdfile_with_timeout(
            root,
            true,
            &["--seconds".as_ref(), "1".as_ref(), path.as_os_str()],
        );
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(
            output.status.success() && log.contains(&format!("first=Some(\"{marker}\")")),
            "{log}"
        );
        let saved = TabSession::decode(&fs::read_to_string(&settings).unwrap(), |s| {
            mdshared_ui::window_state::WindowState::from_setting(s).is_some()
        })
        .unwrap();
        assert_eq!(saved.active_index(), index);
        assert_eq!(
            saved
                .snapshot()
                .window
                .tab
                .as_ref()
                .unwrap()
                .folder
                .to_path_buf(),
            *path
        );
    }
}

#[cfg(windows)]
#[test]
fn twenty_tabs_load_only_the_foreground_and_append_cli() {
    use mdfile_core::{
        address::{NoEnv, parse_address},
        listing::{Column, Sort},
        session::{Tab, TabSession, View},
        state::TabDescriptor,
    };
    let Some(fixture) = Fixture::new(true) else {
        return;
    };
    let root = &fixture.0;
    let settings = root.join("local/mdfile/settings.ini");
    fs::create_dir(settings.parent().unwrap()).unwrap();
    let local = root.join("live");
    fs::create_dir(&local).unwrap();
    fs::write(local.join("a"), b"a").unwrap();
    fs::write(local.join("z"), b"larger").unwrap();
    let folder = |path: &Path| {
        parse_address(&path.to_str().unwrap().replace('%', "%%"), None, &NoEnv)
            .unwrap()
            .as_folder()
            .unwrap()
            .clone()
    };
    let mut tabs = (0..20)
        .map(|i| {
            if i == 3 {
                return TabDescriptor::Home;
            }
            let path = match i {
                2 | 19 => PathBuf::from(format!(r"\\offline.invalid\share\{i}")),
                7 => local.clone(),
                _ => root.join(format!("inactive-{i}")),
            };
            TabDescriptor::Folder(Tab {
                folder: folder(&path),
                view: [View::Details, View::Grid, View::Tree][i % 3],
                sort: Sort {
                    column: Column::Size,
                    descending: i % 2 != 0,
                },
            })
        })
        .collect::<Vec<_>>();
    for (active, append) in [(3, false), (7, false), (7, true)] {
        let mut session = TabSession::default();
        session.set_tabs(&tabs, active).unwrap();
        fs::write(&settings, session.encode()).unwrap();
        let mut args = vec!["--seconds".as_ref(), "1".as_ref()];
        let cli = root.join("profile");
        if append {
            args.push(cli.as_os_str());
            tabs.push(TabDescriptor::folder(folder(&cli)));
        }
        let output = run_mdfile_with_timeout(root, true, &args);
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(
            output.status.success()
                && !log.contains("session disabled")
                && !log.contains("not confirmed")
                && !log.contains("cannot queue"),
            "{log}"
        );
        let active = if append { 20 } else { active };
        assert!(
            log.contains(&format!(
                "tabs={} active={active} home={}",
                tabs.len(),
                active == 3
            )),
            "{log}"
        );
        let loads: Vec<_> = log
            .lines()
            .filter_map(|s| s.strip_prefix("mdfile: listing folder="))
            .collect();
        if active == 3 {
            assert!(loads.is_empty() && !log.contains("mdfile: ready"), "{log}");
        } else {
            let expected = if append { &cli } else { &local };
            assert_eq!(loads, [expected.to_str().unwrap()], "{log}");
            assert!(
                log.contains(if append {
                    "sort=Name descending=false rows=0"
                } else {
                    "sort=Size descending=true rows=2 first=Some(\"z\")"
                }),
                "{log}"
            );
        }
        let disk = TabSession::decode(&fs::read_to_string(&settings).unwrap(), |s| {
            mdshared_ui::window_state::WindowState::from_setting(s).is_some()
        })
        .unwrap();
        assert_eq!(disk.tabs(), tabs);
        assert_eq!(disk.active_index(), active);
        assert!(disk.snapshot().window.placement.is_some());
    }
}

#[cfg(windows)]
#[test]
fn window_restores_installed_sort_and_honors_explicit_folder_and_no_state() {
    let Some(fixture) = Fixture::new(true) else {
        return;
    };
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
    let run = |label: &str, state, arg: Option<&Path>| {
        let mut args = vec!["--seconds".as_ref(), "1".as_ref()];
        if let Some(path) = arg {
            args.push(path.as_os_str());
        }
        eprintln!("session launch {label}");
        let start = Instant::now();
        let output = run_mdfile_with_timeout(root, state, &args);
        let log = String::from_utf8(output.stderr).unwrap();
        eprintln!(
            "session launch {label}, {:?} including lock wait, {}; stderr:\n{log}",
            start.elapsed(),
            output.status
        );
        assert!(output.status.success(), "{label}: child failed");
        if let Some(line) = log.lines().find(|line| line.contains("session disabled")) {
            if line.ends_with("(TimedOut)") {
                panic!(
                    "{label}: session open timeout (10 ms budget); fallback invalidates restore check"
                );
            }
            panic!("{label}: session open error; fallback invalidates restore check");
        }
        assert!(
            !log.contains("not confirmed"),
            "{label}: shutdown did not confirm save"
        );
        log
    };
    let log = run("1/6 initial explicit folder", true, Some(&folder));
    assert!(
        log.contains("sort=Name descending=false rows=2 first=Some(\"a.txt\")"),
        "initial folder or sort mismatch"
    );
    let saved = fs::read_to_string(&settings).unwrap();
    assert!(saved.contains(&format!("folder={}\n", folder.display())));
    let place = saved
        .lines()
        .find_map(|s| s.strip_prefix("placement="))
        .unwrap();
    // Ask toolkit restore to clamp a monitor-sized normal window to the
    // current work area. This includes taskbars along the top or left.
    let mut seeded = mdshared_ui::window_state::WindowState::from_setting(place).unwrap();
    let scale = seeded.scale;
    seeded.maximized = false;
    seeded.rect = mdshared_ui::gfx::Rect::new(
        0.,
        0.,
        seeded.monitor.size.0 as f32 / scale,
        seeded.monitor.size.1 as f32 / scale,
    );
    fs::write(&settings, saved.replace(place, &seeded.to_setting())).unwrap();
    let work = observed_bounds(&run("2/6 monitor-sized restore", true, None));
    let expected = inset_bounds(work, scale);
    if let Some([x, y, w, h]) = expected {
        seeded.rect = mdshared_ui::gfx::Rect::new(x, y, w, h);
    } else {
        eprintln!("Skipping distinct placement assertion: work area at window minimum");
    }
    let sorted = saved
        .replace("sort=name:asc", "sort=size:desc")
        .replace(place, &seeded.to_setting());
    fs::write(&settings, &sorted).unwrap();

    let log = run("3/6 seeded placement and sort", true, None);
    // Measured from the presented window, independent of settings contents.
    if let Some(expected) = expected {
        let observed = observed_bounds(&log);
        for (actual, wanted) in observed.into_iter().zip(expected) {
            assert!(
                ((actual * scale).round() - (wanted * scale).round()).abs() <= 1.,
                "placement restore mismatch: {expected:?} vs {observed:?}"
            );
        }
    }
    assert!(
        log.contains(&format!(
            "folder={} sort=Size descending=true rows=2 first=Some(\"z.txt\")",
            folder.display()
        )),
        "seeded folder or sort restore mismatch"
    );
    // A one-pixel adjustment may legitimately have changed the settings.
    // Only the next restart, from the actual settled placement, must be inert.
    let stable = fs::read_to_string(&settings).unwrap();
    fs::remove_file(&lock).unwrap();
    let log = run("4/6 settled restore", true, None);
    assert!(
        log.contains("sort=Size descending=true rows=2 first=Some(\"z.txt\")"),
        "settled sort restore mismatch"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), stable);
    assert!(!lock.exists(), "unchanged restore started a writer");

    // An unreadable Details entry would report an error if its worker ran.
    let widths = settings.with_file_name("details.ini");
    fs::create_dir(&widths).unwrap();
    let log = run("5/6 no state", false, None);
    assert!(
        log.contains("default.txt") && !log.contains("column widths"),
        "{log}"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), stable);
    assert!(!lock.exists());
    fs::remove_dir(widths).unwrap();

    let log = run("6/6 explicit override", true, Some(&other));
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
