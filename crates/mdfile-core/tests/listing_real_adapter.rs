//! Integration smoke test for the real `FolderRead` / `DirWatcher` adapters.
//!
//! Kept separate from `mdfile-core`'s unit tests so the unit suite remains
//! completely disk-free and wall-clock-free.

use mdfile_core::address::{NoEnv, parse_address};
use mdfile_core::listing::real::real_pane_listing;
use mdfile_core::listing::{PanePhase, WatchStatus};
use mdfile_core::location::PathRoot;
use mdfile_core::net::{MappedDriveTable, NetServices, ServerKey};
use mdshared_app::dirlist::Kind;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[test]
fn real_adapter_smoke_lists_temp_dir_and_registers_watch_async() {
    let unique = format!(
        "mdfile-listing-smoke-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let temp_dir: PathBuf = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    std::fs::write(temp_dir.join("beta.txt"), b"hello").expect("write beta");
    std::fs::write(temp_dir.join("alpha.txt"), b"world").expect("write alpha");

    let location =
        parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");

    let net = NetServices::default();
    let woken = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&woken);
    let mut pane = real_pane_listing(&net, move || w.store(true, Ordering::Release));
    pane.navigate(location.clone(), Instant::now());

    // Poll until the background FolderRead completes AND the async watcher registers.
    let deadline = Instant::now() + Duration::from_secs(5);
    while (pane.phase().is_loading() || matches!(pane.watch_status(), WatchStatus::Pending { .. }))
        && Instant::now() < deadline
    {
        pane.poll(Instant::now());
        if pane.phase().is_loading() || matches!(pane.watch_status(), WatchStatus::Pending { .. }) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    let names: Vec<String> = pane
        .visible_entries()
        .map(|entry| entry.name.clone())
        .collect();
    let phase = pane.phase().clone();
    let watch_status = pane.watch_status().clone();
    drop(pane);
    let _ = std::fs::remove_dir_all(&temp_dir);

    assert_eq!(phase, PanePhase::Ready { location });
    assert_eq!(names, vec!["alpha.txt", "beta.txt"]);
    assert_eq!(watch_status, WatchStatus::Active);
}

#[test]
fn remote_classified_drive_streams_via_net_worker_and_releases_permits() {
    let unique = format!(
        "mdfile-remote-worker-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let temp_dir: PathBuf = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(temp_dir.join("sub_dir")).expect("create sub_dir");
    std::fs::write(temp_dir.join("zeta.txt"), b"12345").expect("write zeta");
    std::fs::write(temp_dir.join("alpha.txt"), b"abc").expect("write alpha");

    let location =
        parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");

    let drives = MappedDriveTable::new();
    let expected_server = match location.as_folder().map(|f| f.root()) {
        Some(PathRoot::Drive(letter)) => {
            drives.set_mapped_unc(*letter, "Test-NAS");
            Some(ServerKey::unc("test-nas"))
        }
        _ => None,
    };

    let net = NetServices::with_classifier(Arc::new(drives));
    let mut pane = real_pane_listing(&net, || {});
    pane.navigate(location.clone(), Instant::now());

    let deadline = Instant::now() + Duration::from_secs(5);
    while (pane.phase().is_loading() || matches!(pane.watch_status(), WatchStatus::Pending { .. }))
        && Instant::now() < deadline
    {
        pane.poll(Instant::now());
        if pane.phase().is_loading() || matches!(pane.watch_status(), WatchStatus::Pending { .. }) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    let entries: Vec<(String, Kind, u64)> = pane
        .visible_entries()
        .map(|entry| (entry.name.clone(), entry.kind, entry.size))
        .collect();
    let phase = pane.phase().clone();
    let watch_status = pane.watch_status().clone();
    drop(pane);
    let _ = std::fs::remove_dir_all(&temp_dir);

    assert_eq!(phase, PanePhase::Ready { location });
    assert_eq!(watch_status, WatchStatus::Active);
    assert_eq!(
        entries,
        vec![
            ("sub_dir".to_string(), Kind::Folder, 0),
            ("alpha.txt".to_string(), Kind::File, 3),
            ("zeta.txt".to_string(), Kind::File, 5),
        ]
    );
    if let Some(server) = expected_server {
        assert_eq!(net.limiter().in_flight_ops(&server), 0);
        assert_eq!(net.limiter().in_flight_watches(&server), 0);
    }
}
