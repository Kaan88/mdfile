//! The driver's process handling against the stand-in helper: real processes, pipes, deadlines
//! and kills, on any platform. What this cannot check is the shell itself (see the README).

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use s4_menu::protocol::{Request, Response};
use s4_menu::session::{Helper, Outcome};
use s4_menu::watch::Policy;

const FAKE: &str = env!("CARGO_BIN_EXE_fakehelper");
const DRIVER: &str = env!("CARGO_BIN_EXE_driver");
const MS: fn(u64) -> Duration = Duration::from_millis;

fn assert_process_gone(pid: u32) {
    #[cfg(windows)]
    assert_eq!(s4_menu::win::process_alive(pid), Some(false));
    #[cfg(target_os = "linux")]
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
}

fn start(args: &[&str]) -> Helper {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    Helper::start(Path::new(FAKE), &args, Duration::from_secs(5)).expect("fakehelper starts")
}

fn build(h: &mut Helper, stall_ms: u64, crash: bool) -> Request {
    Request::Build {
        id: h.next_id(),
        paths: vec![r"C:\t\s4-test.zip".into()],
        cmf: 0,
        icons: true,
        stall_ms,
        crash,
    }
}

#[test]
fn a_build_is_answered_and_submenus_fill_on_demand() {
    let mut h = start(&[]);
    let req = build(&mut h, 0, false);
    let Outcome::Answer {
        resp: Response::Tree { menu, .. }, ..
    } = h.call(&req, Policy::menu(MS(2000)), |_| {})
    else {
        panic!("no tree")
    };
    assert_eq!(menu.items.len(), 9);
    let id = h.next_id();
    let Outcome::Answer {
        resp: Response::Submenu { filled, path, .. },
        ..
    } = h.call(&Request::Expand { id, path: vec![2], icons: true }, Policy::menu(MS(2000)), |_| {})
    else {
        panic!("no submenu")
    };
    assert_eq!(path, vec![2]);
    assert!(filled.late());
    let id = h.next_id();
    let Outcome::Answer {
        resp: Response::Error { during, .. }, ..
    } = h.call(&Request::Expand { id, path: vec![0], icons: true }, Policy::menu(MS(2000)), |_| {})
    else {
        panic!("no error")
    };
    assert_eq!(during, "expand");
    h.quit();
}

#[test]
fn a_stalled_build_is_killed_at_the_deadline_and_a_new_helper_answers() {
    let mut h = start(&[]);
    let old = h.pid;
    let req = build(&mut h, 30_000, false);
    let t = Instant::now();
    let out = h.call(&req, Policy::menu(MS(300)), |_| {});
    let took = t.elapsed();
    let Outcome::Killed { after, .. } = out else { panic!("not killed: {out:?}") };
    assert!(after >= MS(300) && took < MS(3000), "killed after {after:?}, call took {took:?}");
    assert!(!h.alive);
    #[cfg(target_os = "linux")]
    assert!(!Path::new(&format!("/proc/{old}")).exists(), "the stalled process is gone");
    h.restart(Duration::from_secs(5)).unwrap();
    assert_ne!(h.pid, old);
    let req = build(&mut h, 0, false);
    assert!(matches!(h.call(&req, Policy::menu(MS(2000)), |_| {}), Outcome::Answer { resp: Response::Tree { .. }, .. }));
    h.quit();
}

#[test]
fn a_crash_mid_build_is_noticed_without_waiting_for_the_deadline() {
    let mut h = start(&[]);
    let req = build(&mut h, 0, true);
    let t = Instant::now();
    let out = h.call(&req, Policy::menu(MS(5000)), |_| {});
    assert!(matches!(out, Outcome::Died { .. }), "{out:?}");
    assert!(t.elapsed() < MS(2000), "noticed at once, not at the deadline");
    // writing to a dead helper fails cleanly
    let req = build(&mut h, 0, false);
    assert!(matches!(h.call(&req, Policy::menu(MS(500)), |_| {}), Outcome::SendFailed(_)));
}

#[test]
fn a_slow_invoke_warns_but_is_not_killed() {
    let mut h = start(&[]);
    let id = h.next_id();
    let mut warned = 0;
    let out = h.call(&Request::Invoke { id, cmd: s4_menu::fake::SLOW_CMD }, Policy::invoke(MS(300)), |_| warned += 1);
    let Outcome::Answer {
        resp: Response::Invoked { verb, .. },
        warned: w,
        ..
    } = out
    else {
        panic!("{out:?}")
    };
    assert_eq!(verb.as_deref(), Some("slow"));
    assert!(w);
    assert_eq!(warned, 1);
    assert!(h.alive);
    h.quit();
}

#[test]
fn extension_chatter_on_stdout_does_not_break_the_protocol() {
    let mut h = start(&["--noise"]);
    let req = build(&mut h, 0, false);
    assert!(matches!(h.call(&req, Policy::menu(MS(2000)), |_| {}), Outcome::Answer { resp: Response::Tree { .. }, .. }));
    assert!(h.noise.iter().any(|n| n.contains("says hello")));
    assert!(h.noise.iter().any(|n| n.contains("chatter while working on build")));
    h.quit();
}

#[test]
fn an_answer_to_an_earlier_request_is_not_taken_for_the_current_one() {
    let mut h = start(&[]);
    // the first request is sent without waiting (as the popup window does); its answer comes
    // first and must be counted as stale, not returned for the second
    let first = h.next_id();
    h.send(&Request::Release { id: first }).unwrap();
    let second = h.next_id();
    let out = h.call(&Request::Release { id: second }, Policy::housekeeping(), |_| {});
    assert!(matches!(out, Outcome::Answer { resp: Response::Released { id }, .. } if id == second), "{out:?}");
    assert_eq!(h.stale, 1);
    h.quit();
}

#[test]
fn a_helper_that_never_gets_ready_is_killed() {
    let t = Instant::now();
    let r = Helper::start(Path::new(FAKE), &["--no-ready".into()], MS(300));
    assert!(r.is_err_and(|e| e.contains("not ready")));
    assert!(t.elapsed() < MS(3000));
}

#[test]
fn a_child_with_closed_stdout_is_killed_at_the_deadline() {
    let mut h = start(&["--close-stdout"]);
    let pid = h.pid;
    let req = build(&mut h, 0, false);
    let t = Instant::now();
    let out = h.call(&req, Policy::menu(MS(300)), |_| {});
    assert!(matches!(out, Outcome::Killed { after, .. } if after >= MS(300)), "{out:?}");
    assert!(t.elapsed() < MS(2500));
    assert_process_gone(pid);
}

#[test]
fn a_request_blocked_in_the_stdin_pipe_keeps_its_deadline() {
    let mut h = start(&["--block-stdin"]);
    let pid = h.pid;
    let req = Request::Build {
        id: h.next_id(),
        paths: vec!["x".repeat(1024 * 1024)],
        cmf: 0,
        icons: false,
        stall_ms: 0,
        crash: false,
    };
    let t = Instant::now();
    let out = h.call(&req, Policy::menu(MS(300)), |_| {});
    assert!(matches!(out, Outcome::Killed { after, .. } if after >= MS(300)), "{out:?}");
    assert!(t.elapsed() < MS(2500));
    assert_process_gone(pid);
}

#[test]
fn bye_does_not_allow_the_child_to_stay_alive() {
    let h = start(&["--bye-then-stall"]);
    let pid = h.pid;
    let t = Instant::now();
    h.quit();
    assert!(t.elapsed() < MS(2500));
    assert_process_gone(pid);
}

fn driver(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(DRIVER).arg("--helper").arg(FAKE).args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_driver_prints_trees_and_the_table() {
    let dir = std::env::temp_dir().join(format!("s4-driver-test-{}", std::process::id()));
    let json = dir.join("out.json");
    let icons = dir.join("icons");
    std::fs::create_dir_all(&dir).unwrap();
    let (ok, out, err) = driver(&[
        "tree",
        "--runs",
        "2",
        "--json",
        json.to_str().unwrap(),
        "--icons-dir",
        icons.to_str().unwrap(),
        r"C:\t\a.zip",
        r"C:\t\b.txt",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("7-Zip ▸  [0 → 3 via IContextMenu3"), "{out}");
    assert!(out.contains("| .zip | a.zip | 12 / 13 | 1 | 0 | ? | 2 (2 / 0) | 1 / 1 / 0 | 3 | 5 | 5 |"), "{out}");
    assert!(out.contains("| .txt | b.txt |"));
    assert!(out.contains("Time to the tree, cold (first build in a fresh helper): median 5 ms"), "{out}");
    let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    assert_eq!(doc["rows"].as_array().unwrap().len(), 2);
    assert!(doc["rows"][0]["first_click_ms"].as_f64().is_some_and(|ms| ms > 0.0));
    let pngs = std::fs::read_dir(&icons).unwrap().count();
    assert_eq!(pngs, 2, "one icon per sample");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_driver_stall_and_crash_commands_recover() {
    let (ok, out, err) = driver(&["stall", "--stall-ms", "20000", "--deadline-ms", "300", r"C:\t\a.zip"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("1. stalled build: no answer in 300 ms: helper killed"), "{out}");
    assert!(out.contains("4. next build answered: 8 entries"), "{out}");
    let (ok, out, err) = driver(&["crash", r"C:\t\a.zip"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("1. crashing build: helper died"), "{out}");
    assert!(out.contains("4. next build answered"));
}

#[test]
fn the_driver_invokes_only_on_test_files() {
    let (ok, _, err) = driver(&["invoke", "--verb", "delete", "--wait-s", "0", r"C:\t\report.docx"]);
    assert!(!ok);
    assert!(err.contains("only on a test file"), "{err}");
    let path = s4_menu::fixture::create().unwrap();
    let dir = path.parent().unwrap();
    let path = path.to_str().unwrap();
    let (ok, _, err) = driver(&["invoke", "--label", "Extract Here", "--wait-s", "0", path]);
    assert!(!ok);
    assert!(err.contains("allowlisted canonical verb"), "{err}");
    let (ok, _, err) = driver(&["invoke", "--id", "60", "--wait-s", "0", path]);
    assert!(!ok);
    assert!(err.contains("allowlisted canonical verb"), "{err}");
    let (ok, out, err) = driver(&["invoke", "--verb", "open", "--wait-s", "0", path]);
    assert!(ok, "{err}");
    assert!(out.contains("invoked: verb Some(\"open\")"), "{out}");
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(dir.join(".s4-fixture")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn the_driver_shows_usage_on_bad_arguments() {
    let (ok, _, err) = driver(&["--bogus"]);
    assert!(!ok && err.contains("usage: driver"));
    let (ok, _, err) = driver(&["tree", "--together", r"C:\a\x", r"C:\b\y"]);
    assert!(!ok && err.contains("must share one folder"), "{err}");
}
