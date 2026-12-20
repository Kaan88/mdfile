use super::*;

fn request() -> serde_json::Value {
    json!({
        "id": "00000000-0000-5000-8000-000000000001",
        "campaign": "00000000-0000-4000-8000-000000000002",
        "boot": "00000000-0000-4000-8000-000000000003",
        "mode": "warm", "state": "disabled", "expected": 1000, "index": 1, "fixture": r"C:\generated"
    })
}

fn args() -> Vec<OsString> {
    vec!["--measure-m1".into(), "--".into(), r"C:\generated".into()]
}

#[test]
fn strict_pair_and_local_request() {
    let text = request().to_string();
    assert!(Request::decode(&args(), &text).is_ok());
    assert!(Request::decode(&args()[1..], &text).is_err());
    let mut extra = args();
    extra.push("--startup-trace".into());
    assert!(Request::decode(&extra, &text).is_err());
    for (field, value) in [
        ("mode", json!("scroll")),
        ("state", json!("personal")),
        ("expected", json!(0)),
        ("fixture", json!(r"C:\other")),
        ("id", json!("bad")),
        ("index", json!(31)),
        ("path", json!("result.json")),
    ] {
        let mut r = request();
        r[field] = value;
        assert!(Request::decode(&args(), &r.to_string()).is_err());
    }
    for path in [
        r"\\host\share",
        r"\\?\C:\data",
        r"C:\one\..\two",
        r"C:\",
        r"C:\one:two",
    ] {
        let mut argv = args();
        argv[2] = path.into();
        let mut r = request();
        r["fixture"] = path.into();
        assert!(Request::decode(&argv, &r.to_string()).is_err());
    }
}

#[test]
#[cfg(windows)]
fn empty_state_requires_private_system_profile_and_both_workers() {
    let system = std::path::Path::new(r"C:\Windows");
    let profile = std::path::Path::new(r"C:\run\profile");
    let path = profile.join("mdfile/settings.ini");
    assert!(check_profile(profile, Some(system), Some(&path), false).is_ok());
    assert!(check_profile(profile, Some(system), Some(system), false).is_err());
    for (path, disabled) in [
        (r"D:\scratch\profile", false),
        (r"C:\run\profile", true),
        (r"\\host\shared\profile", false),
        (r"profile", false),
    ] {
        let profile = std::path::Path::new(path);
        let path = profile.join("mdfile/settings.ini");
        assert!(check_profile(profile, Some(system), Some(&path), disabled).is_err());
    }
    let mut s = session();
    assert!(s.workers(true, true).is_err());
    s.request.state = State::Empty;
    assert!(s.workers(false, true).is_err());
    assert!(s.workers(true, false).is_err());
    s.workers(true, true).unwrap();
}

#[test]
fn fixture_alone_is_local_without_live_discovery() {
    use mdfile_core::net::{DriveClassifier, DriveRemote};
    let mut s = session();
    s.request.fixture = r"d:\generated".into();
    let classifier = s.classifier();
    assert_eq!(classifier.classify_drive('D'), DriveRemote::Local);
    assert_eq!(
        classifier.classify_drive('C'),
        DriveRemote::RemoteUnknownServer
    );
}

fn session() -> Session {
    let origin = Instant::now();
    let mut s = Session::new(
        Request::decode(&args(), &request().to_string()).unwrap(),
        origin,
        PathBuf::new(),
        Interval::between(
            origin,
            origin + Duration::from_millis(1),
            origin + Duration::from_millis(3),
        ),
    );
    s.post_present_checks = Some(Interval::between(
        origin,
        origin + Duration::from_millis(5),
        origin + Duration::from_millis(6),
    ));
    s.first = 1;
    s.observe_client(Client {
        logical_size: (1280., 800.),
        sidebar_width: 240.,
        painted_pins: 7,
        scale: 1.,
        dark: false,
        background: true,
        a11y_compiled: cfg!(feature = "a11y"),
    })
    .unwrap();
    s
}

fn paint(complete: bool) -> Paint {
    Paint {
        rows: if complete { 1000 } else { 100 },
        complete,
        offset: 0.,
        files: 2,
        drawn: 2,
    }
}

#[test]
fn hidden_and_wrong_reports_cannot_advance_marks_but_matching_repeat_can() {
    let mut s = session();
    let now = s.origin + Duration::from_millis(10);
    s.drawn(2, now, Some(paint(false)));
    s.rows_presented(2, now, false);
    s.rows_presented(3, now, true);
    assert!(s.usable.is_none());
    s.rows_presented(2, now + Duration::from_millis(1), true);
    s.rows_presented(2, now + Duration::from_millis(2), true);
    assert_eq!(s.usable.unwrap().ms, 11.);
    assert!(s.complete.is_none());
    s.drawn(3, now, None);
    s.rows_presented(3, now, true);
    assert!(s.complete.is_none());
    s.drawn(4, now, Some(paint(true)));
    s.rows_presented(4, now + Duration::from_millis(5), true);
    assert_eq!(s.complete.unwrap().frame, 4);
    assert_eq!(s.usable.unwrap().rows, 100);
    assert!(!s.idle_done(now));
    assert!(s.idle_done(s.idle_deadline()));
}

#[test]
fn row_marks_keep_precision_before_immediate_scroll() {
    let mut s = session();
    let streamed = s.origin + Duration::from_nanos(417_046_000);
    let complete = s.origin + Duration::from_nanos(417_048_000);
    s.drawn(2, streamed, Some(paint(false)));
    s.rows_presented(2, streamed, true);
    s.drawn(3, complete, Some(paint(true)));
    s.rows_presented(3, complete, true);
    let usable_ms = s.usable.unwrap().ms;
    let complete_ms = s.complete.unwrap().ms;
    assert!(
        complete_ms <= 417.04895,
        "scroll starts before {complete_ms}"
    );
    assert!((usable_ms - 417.046).abs() < 1e-9);
    assert!((complete_ms - 417.048).abs() < 1e-9);
}

// Control registration independently of the real directory read. Do not
// depend on catching a native watch between its start and its first wake.
#[derive(Clone, Default)]
struct WatchGate(std::rc::Rc<std::cell::Cell<bool>>);

impl FolderWatcher for WatchGate {
    type Watch = Self;
    type Pending = Self;
    fn start_watch(
        &mut self,
        _: &mdfile_core::location::FolderPath,
        _: mdfile_core::listing::WatchOptions,
    ) -> io::Result<mdfile_core::listing::WatchInit<Self>> {
        Ok(mdfile_core::listing::WatchInit::Started(self.clone()))
    }
}

impl mdfile_core::listing::PendingWatch for WatchGate {
    type Watch = Self;
    fn poll_ready(&mut self) -> mdfile_core::listing::WatchStart<Self> {
        use mdfile_core::listing::WatchStart;
        if self.0.get() {
            WatchStart::Ready(self.clone())
        } else {
            WatchStart::Pending
        }
    }
    fn is_in_flight(&self) -> bool {
        !self.0.get()
    }
    fn cancel(&mut self) {}
}

impl mdfile_core::listing::WatchHandle for WatchGate {
    fn take(&mut self) -> Vec<mdshared_app::dirwatch::Signal> {
        vec![]
    }
}

#[test]
fn coalesced_view_requires_active_watch_before_create_new_result() {
    let mut s = session();
    s.dir = std::env::temp_dir().join(format!("mdfile-m1-result-{}", std::process::id()));
    std::fs::create_dir(&s.dir).unwrap();
    let fixture = s.dir.join("fixture");
    std::fs::create_dir(&fixture).unwrap();
    File::create_new(fixture.join("one.txt")).unwrap();
    let gate = WatchGate::default();
    let mut pane = PaneListing::new(RealFolderReader::new(|| {}), gate.clone());
    pane.navigate(
        crate::navigation::start_folder(&fixture).unwrap().into(),
        s.origin,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(pane.phase(), PanePhase::Ready { .. }) {
        assert!(Instant::now() < deadline, "{:?}", pane.phase());
        std::thread::yield_now();
        pane.poll(s.origin);
    }
    s.generation = Some(pane.generation());
    s.request.expected = 1;
    let trace = StartupTrace::new(s.origin, true);
    s.drawn(2, s.origin, Some(paint(false)));
    s.drawn(
        3,
        s.origin,
        Some(Paint {
            rows: 1,
            ..paint(true)
        }),
    );
    s.rows_presented(3, s.origin + Duration::from_millis(20), true);
    let path = s.dir.join("result.json");
    let error = s.finish(&trace, &pane).unwrap_err().to_string();
    assert!(
        error.contains("expected active local watch at finish, got Pending"),
        "{error}"
    );
    assert!(!path.exists());
    gate.0.set(true);
    pane.poll(s.origin);
    s.finish(&trace, &pane).unwrap();
    assert_eq!(
        s.finish(&trace, &pane).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let result: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(result["usable"]["kind"], "complete");
    assert_eq!(result["client"]["background"], true);
    assert_eq!(result["client"]["sidebar_width"], 240.);
    assert_eq!(result["client"]["painted_pins"], 7);
    assert_eq!(result["final_watch"], "active_local");
    assert_eq!(result["preflight"]["duration_ms"], 2.);
    assert_eq!(result["post_present_checks"]["duration_ms"], 1.);
    assert_eq!(result["client"]["logical_size"][0], 1280.);
    let client = s.client.unwrap();
    assert!(
        s.observe_client(Client {
            scale: 1.5,
            ..client
        })
        .is_err()
    );
    assert_eq!(result["usable"]["ms"], result["complete"]["ms"]);
    assert!(result.get("scroll").is_none());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir_all(fixture).unwrap();
    std::fs::remove_dir(s.dir).unwrap();
}

#[test]
fn scroll_misses_and_per_frame_coverage() {
    let mut s = Scroll::default();
    let cost = Duration::from_micros(8001);
    s.record(None).unwrap();
    s.record(Some((paint(true), cost))).unwrap();
    assert_eq!(s.attempts_ms, [None, Some(8.001)]);
    assert_eq!(s.min_file_rows, Some(2));
    assert!(s.record(Some((paint(true), cost))).is_err());
    for (files, drawn) in [(0, 0), (1, 2)] {
        let frame = Paint {
            offset: 3.,
            files,
            drawn,
            ..paint(true)
        };
        assert!(s.record(Some((frame, cost))).is_err());
    }
}
