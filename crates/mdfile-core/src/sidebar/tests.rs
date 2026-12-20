use super::*;

#[test]
fn ambiguous_events_retire_uncertain_roots_without_claiming_reconnect() {
    let inbox = Inbox::default();
    let mut feed = Snapshot::default();
    let rows = vec![
        Volume::fast(r"C:\".into(), Kind::Fixed),
        mapping(),
        Volume::fast(r"Y:\".into(), Kind::Network),
    ];
    let rootless = VolumeEvent::Arrived {
        root: None,
        network: true,
        media: false,
    };
    feed.invalidate(std::slice::from_ref(&rootless));
    feed.publish(&inbox);
    assert!(inbox.latest.lock().unwrap().take().unwrap().changed('Y'));
    feed.enumerate(rows.clone()).unwrap();
    feed.publish(&inbox);
    inbox.latest.lock().unwrap().take();
    for event in [
        VolumeEvent::Removed {
            root: Some(r"\\other\share".into()),
            network: true,
            media: false,
        },
        rootless,
    ] {
        let all_remote = matches!(event, VolumeEvent::Arrived { .. });
        feed.invalidate(&[event]);
        feed.publish(&inbox);
        let update = inbox.latest.lock().unwrap().take().unwrap();
        assert!(update.changed('Y') && update.unresolved('Y') && !update.arrived('Y'));
        assert_eq!(update.changed('Z'), all_remote);
        assert!(!update.changed('C'));
        feed.enumerate(rows.clone()).unwrap();
        feed.publish(&inbox);
        inbox.latest.lock().unwrap().take();
    }
}

#[test]
fn failed_probe_keeps_only_comparison_identity_until_retirement() {
    for status in [ProbeStatus::NotResponding, ProbeStatus::Unavailable] {
        for (next, retire, changed) in [("A", false, false), ("B", false, true), ("B", true, false)]
        {
            let mut feed = Snapshot::default();
            let inbox = Inbox::default();
            let publish = |feed: &mut Snapshot| {
                feed.publish(&inbox);
                inbox.latest.lock().unwrap().take().unwrap()
            };
            let fast = || Volume::fast(r"E:\".into(), Kind::Fixed);
            let confirmed = |guid: &str| {
                let mut row = fast();
                row.guid = Some(guid.into());
                row.identity_confirmed = true;
                row.label = Some("name".into());
                row.status = ProbeStatus::Ready;
                row
            };
            feed.enumerate(vec![fast()]).unwrap();
            feed.drain(|| vec![confirmed("A")], || true);
            assert!(!publish(&mut feed).changed('E'));
            let mut batch = feed.enumerate(vec![fast()]).unwrap();
            batch[0].status = status;
            feed.drain(|| std::mem::take(&mut batch), || false);
            let failed = publish(&mut feed);
            assert!(!failed.changed('E'));
            let row = &failed.rows[0];
            assert_eq!(row.status, status);
            assert!(!row.identity_confirmed && row.guid.is_none() && row.label.is_none());
            if retire {
                feed.invalidate(&[VolumeEvent::Removed {
                    root: Some(fast().root),
                    network: false,
                    media: true,
                }]);
                assert!(publish(&mut feed).changed('E'));
            }
            feed.enumerate(vec![fast()]).unwrap();
            assert_eq!(publish(&mut feed).changed('E'), retire);
            feed.drain(|| vec![confirmed(next)], || true);
            assert_eq!(publish(&mut feed).changed('E'), changed);
        }
    }
}

#[test]
fn published_retirement_revokes_only_its_drive_before_host_wake() {
    let feed = DriveFeed {
        inbox: Arc::default(),
        signal: mpsc::sync_channel(1).0,
    };
    let old = feed.retirement('E');
    let other = feed.retirement('C');
    Snapshot {
        changed_roots: bit('E'),
        ..Default::default()
    }
    .publish(&feed.inbox);
    assert!(old.load(Ordering::Acquire));
    assert!(!other.load(Ordering::Acquire));
    assert!(feed.retirement('E').load(Ordering::Acquire));
    assert!(feed.take().unwrap().changed('E'));
    assert!(!feed.retirement('E').load(Ordering::Acquire));
    assert!(old.load(Ordering::Acquire));
}

#[test]
fn probe_identity_changes_publish_only_after_enrichment() {
    let inbox = Inbox::default();
    let mut feed = Snapshot::default();
    let mut v = Volume::fast(r"E:\".into(), Kind::Fixed);
    feed.enumerate(vec![v.clone()]).unwrap();
    for (kind, guid, expected) in [
        (Kind::Fixed, "one", false),
        (Kind::Fixed, "ONE", false),
        (Kind::Fixed, "two", true),
        (Kind::Removable, "two", true),
    ] {
        v.identity_confirmed = true;
        v.kind = kind;
        v.guid = Some(guid.into());
        feed.drain(|| vec![v.clone()], || true);
        feed.publish(&inbox);
        assert_eq!(
            inbox
                .latest
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .topology_changed(),
            expected
        );
    }
}

#[test]
fn replacement_publications_retire_gestures_on_both_edges_and_silent_kind_change() {
    let inbox = Inbox::default();
    let mut feed = Snapshot::default();
    let send = |feed: &mut Snapshot| {
        feed.publish(&inbox);
        inbox.latest.lock().unwrap().take().unwrap()
    };
    let live = |kind| vec![Volume::fast(r"Z:\".into(), kind)];
    feed.enumerate(live(Kind::Network)).unwrap();
    send(&mut feed);
    feed.invalidate(&[VolumeEvent::Arrived {
        root: Some(r"Z:\".into()),
        network: true,
        media: false,
    }]);
    let invalid = send(&mut feed);
    assert!(invalid.topology_changed() && !invalid.arrived('Z'));
    feed.enumerate(live(Kind::Network)).unwrap();
    let resolved = send(&mut feed);
    assert!(resolved.topology_changed() && resolved.arrived('Z'));
    feed.enumerate(live(Kind::Fixed)).unwrap();
    assert!(send(&mut feed).topology_changed());
    feed.enumerate(live(Kind::Fixed)).unwrap();
    assert!(!send(&mut feed).topology_changed());
}

#[test]
fn review_failed_discovery_invalidates_only_affected_roots_and_preserves_display() {
    let map = DriveMap::default();
    let inbox = Inbox::default();
    let mut snapshot = Snapshot::default();
    snapshot
        .enumerate(vec![
            Volume::fast(r"C:\".into(), Kind::Fixed),
            Volume::fast(r"Z:\".into(), Kind::Fixed),
        ])
        .unwrap();
    snapshot.publish(&inbox);
    let initial = inbox.latest.lock().unwrap().take().unwrap();
    map.install(&initial);
    assert_eq!(map.classify_drive('Z'), DriveRemote::Local);
    snapshot.invalidate(&[VolumeEvent::Removed {
        root: Some(r"Z:\".into()),
        media: false,
        network: false,
    }]);
    assert!(snapshot.enumerate(vec![]).is_err());
    snapshot.publish(&inbox);
    let invalid = inbox.latest.lock().unwrap().take().unwrap();
    map.install(&invalid);
    assert_eq!(invalid.rows, initial.rows);
    assert_eq!(map.classify_drive('C'), DriveRemote::Local);
    assert_eq!(map.classify_drive('Z'), DriveRemote::RemoteUnknownServer);
}

#[test]
fn review_remap_isolates_late_op_failures_and_keeps_worker_permits() {
    use crate::{
        location::{FolderPath, Location, PathRoot},
        net::{NetServices, OpGeneration, OpKind, OpPoll},
    };
    let map = Arc::new(DriveMap::default());
    let net = NetServices::with_classifier(map.clone());
    let location: Location = FolderPath::new(PathRoot::Drive('Z'), vec![]).into();
    let mut snapshot = Snapshot::default();
    let inbox = Inbox::default();
    let mut remap = || {
        snapshot.invalidate(&[VolumeEvent::Arrived {
            root: Some(r"Z:\".into()),
            media: false,
            network: true,
        }]);
        snapshot
            .enumerate(vec![Volume::fast(r"Z:\".into(), Kind::Network)])
            .unwrap();
        snapshot.publish(&inbox);
        map.install(&inbox.latest.lock().unwrap().take().unwrap());
    };
    remap();
    let now = Instant::now();
    let old = net.reachability().server_key(&location).unwrap();
    let (mut pending, worker) = net
        .prepare_op::<io::Result<()>>(
            location.clone(),
            OpKind::Stat,
            OpGeneration::new(1),
            None,
            now,
            None,
        )
        .unwrap();
    net.reachability().record_timeout_server(&old, now);
    remap();
    assert!(net.reachability().check_location(&location, now).is_none());
    let end = pending.deadline_at();
    assert!(matches!(pending.poll_io(end), OpPoll::TimedOut { .. }));
    assert!(net.reachability().check_location(&location, end).is_none());
    assert_eq!(net.reachability().server_epoch(&old), 2);
    assert_eq!(net.limiter().total_remote_ops(), 1);
    let replacement = net.acquire(&location, OpKind::FolderRead, end).unwrap();
    assert!(matches!(
        net.acquire(&location, OpKind::Stat, end),
        Err(crate::net::StartOpError::Busy(_))
    ));
    drop(replacement);
    worker.finish(Ok(()));
    assert_eq!(net.limiter().total_remote_ops(), 0);
}

#[test]
fn delayed_cache_seeds_only_unchanged_unprobed_rows() {
    let mut snapshot = Snapshot::default();
    let live = || {
        ['X', 'Y', 'Z']
            .map(|letter| Volume::fast(format!("{letter}:\\").into(), Kind::Network))
            .to_vec()
    };
    let mut cache = live();
    for row in &mut cache {
        row.label = Some("cache".into())
    }
    snapshot.enumerate(live()).unwrap();
    snapshot.rows[1].status = ProbeStatus::Unavailable;
    snapshot.invalidate(&[VolumeEvent::Arrived {
        root: Some(r"Z:\".into()),
        media: false,
        network: true,
    }]);
    snapshot.enumerate(live()).unwrap();
    snapshot.seed(&display_rows(cache));
    assert_eq!(snapshot.rows[0].label.as_deref(), Some("cache"));
    assert_eq!(snapshot.rows[1].status, ProbeStatus::Unavailable);
    assert_eq!(snapshot.rows[2].label, None);
}

#[test]
fn live_classifier_shares_admission_and_quarantine_and_forgets_old_mappings() {
    use crate::{
        location::{FolderPath, Location, PathRoot},
        net::{NetServices, OpKind, ServerKey, StartOpError},
    };
    let drives = Arc::new(DriveMap::default());
    let net = NetServices::with_classifier(drives.clone());
    let probes = net.address_probes();
    let now = Instant::now();
    let z: Location = FolderPath::new(PathRoot::Drive('Z'), vec![]).into();
    let unc: Location = FolderPath::new(PathRoot::unc("NAS", "media"), vec![]).into();
    let update = |v: Volume| DriveUpdate {
        rows: vec![v],
        arrivals: 0,
        changed_roots: 0,
        unresolved: 0,
    };
    drives.install(&update(mapping()));
    let one = net.acquire(&unc, OpKind::FolderRead, now).unwrap();
    let two = probes.acquire(&z, OpKind::Stat, now).unwrap();
    assert!(matches!(
        net.acquire(&z, OpKind::FolderRead, now),
        Err(StartOpError::Busy(_))
    ));
    drop((one, two));
    net.reachability()
        .record_timeout_server(&ServerKey::unc("nas"), now);
    assert!(matches!(
        probes.acquire(&z, OpKind::Completion, now),
        Err(StartOpError::Unreachable(_))
    ));
    let mut unconfirmed = mapping();
    unconfirmed.identity_confirmed = false;
    drives.install(&update(unconfirmed));
    assert_eq!(drives.classify_drive('Z'), DriveRemote::RemoteUnknownServer);
    drives.install(&update(Volume::fast(r"Z:\".into(), Kind::Fixed)));
    assert_eq!(drives.classify_drive('Z'), DriveRemote::Local);
    assert!(net.acquire(&z, OpKind::FolderRead, now).is_ok());
}

#[test]
fn only_an_explicit_matching_network_arrival_survives_coalescing_once() {
    let mut snapshot = Snapshot::default();
    let inbox = Inbox::default();
    let take = || inbox.latest.lock().unwrap().take().unwrap();
    let arrival = |network| VolumeEvent::Arrived {
        root: Some(r"Z:\".into()),
        network,
        media: false,
    };
    let live = || vec![Volume::fast(r"Z:\".into(), Kind::Network)];
    for event in [
        arrival(false),
        VolumeEvent::Changed { root: None },
        arrival(true),
    ] {
        let network = matches!(event, VolumeEvent::Arrived { network: true, .. });
        snapshot.invalidate(&[event]);
        snapshot.enumerate(live()).unwrap();
        snapshot.publish(&inbox);
        snapshot.publish(&inbox);
        let update = take();
        assert_eq!(update.arrived('Z'), network);
        assert!(!update.arrived('X'));
        snapshot.publish(&inbox);
        assert!(!take().arrived('Z'));
    }
    snapshot.invalidate(&[arrival(true)]);
    snapshot.enumerate(live()).unwrap();
    snapshot.publish(&inbox);
    // A later replacement supersedes even an arrival not yet consumed by the host.
    snapshot.invalidate(&[arrival(false)]);
    snapshot.enumerate(live()).unwrap();
    snapshot.publish(&inbox);
    let update = take();
    assert!(update.topology_changed());
    assert!(!update.arrived('Z'));
}

fn fake_launch(feed: &mut Snapshot, succeed: bool) -> (Option<char>, Option<Duration>) {
    let batch = feed
        .enumerate(vec![Volume::fast(r"C:\".into(), Kind::Fixed)])
        .unwrap();
    feed.start_probe(batch, |rows| {
        if succeed {
            Ok(rows[0].letter.unwrap())
        } else {
            Err(io::ErrorKind::WouldBlock.into())
        }
    })
}

#[test]
fn transient_launch_failure_retries_without_watcher_and_success_resets_budget() {
    let mut feed = Snapshot::default();
    for ms in [250, 500] {
        assert_eq!(
            fake_launch(&mut feed, false),
            (None, Some(Duration::from_millis(ms)))
        );
    }
    assert_eq!(fake_launch(&mut feed, true), (Some('C'), None));
    assert_eq!(
        fake_launch(&mut feed, false),
        (None, Some(Duration::from_millis(250)))
    );
}

#[test]
fn successful_enumerations_cannot_extend_a_failed_launch_series() {
    let mut feed = Snapshot::default();
    for ms in [250, 500, 1000] {
        assert_eq!(
            fake_launch(&mut feed, false),
            (None, Some(Duration::from_millis(ms)))
        );
    }
    assert_eq!(fake_launch(&mut feed, false), (None, None));
    assert_eq!(feed.rows[0].letter, Some('C'));
    // A subsequent watcher event can still recover.
    feed.invalidate(&[VolumeEvent::Changed { root: None }]);
    assert_eq!(fake_launch(&mut feed, true), (Some('C'), None));
}

#[test]
fn cache_write_does_not_trigger_a_free_space_write_loop() {
    let mut row = Volume::fast(r"C:\".into(), Kind::Fixed);
    row.space = Some(Space {
        total: 1 << 30,
        available: 1 << 28,
        free: 1 << 28,
    });
    let saved = [row.clone()];
    row.space.as_mut().unwrap().available -= 4096;
    assert!(!needs_save(&saved, std::slice::from_ref(&row)));
    row.space.as_mut().unwrap().available -= 1 << 20;
    assert!(needs_save(&saved, &[row]));
    assert!(needs_save(&saved, &[]));
}

#[test]
fn untrusted_cache_cannot_supply_probe_paths_or_identities() {
    let mut drive = Volume::fast(r"C:\".into(), Kind::Fixed);
    drive.label = Some("system".into());
    drive.guid = Some("stale".into());
    drive.remote_target = Some(r"\\untrusted\share".into());
    drive.identity_confirmed = true;
    let mut rows = vec![drive.clone(), drive.clone()];
    for path in [
        r"\\server\share",
        r"\\?\D:\",
        r"D:\subfolder",
        r"D:",
        r"E:\",
    ] {
        let mut bad = drive.clone();
        bad.root = path.into();
        bad.letter = Some('D');
        rows.push(bad);
    }
    let safe = display_rows(rows);
    assert_eq!(safe.len(), 1);
    let c = &safe[0];
    assert_eq!(c.label.as_deref(), Some("system"));
    assert!(!c.identity_confirmed && c.guid.is_none() && c.remote_target.is_none());
    assert_eq!(c.status, ProbeStatus::Cached);
    let fast = Volume::fast(r"C:\".into(), Kind::Removable);
    let seeded = volumes::seed_from_cache(vec![fast.clone()], &safe);
    assert_eq!(seeded, [fast]);
}

#[test]
fn network_unknown_and_remote_target_never_enter_the_probe_batch() {
    let local = Volume::fast(r"C:\".into(), Kind::Fixed);
    let mut remote = Volume::fast(r"Z:\".into(), Kind::Network);
    remote.label = Some("cached".into());
    let mut mapped = Volume::fast(r"Y:\".into(), Kind::Fixed);
    mapped.remote_target = Some(r"\\server\share".into());
    let rows = vec![
        local.clone(),
        remote,
        mapped,
        Volume::fast(r"X:\".into(), Kind::Unknown),
    ];
    assert_eq!(targets(&rows), [local]);
}

#[test]
fn coalesced_completion_before_or_between_drains_cannot_strand_the_last_row() {
    use std::cell::RefCell;
    let c = Volume::fast(r"C:\".into(), Kind::Fixed);
    let d = Volume::fast(r"D:\".into(), Kind::Fixed);
    for between in [false, true] {
        let mut feed = Snapshot::default();
        let mut batch = feed.enumerate(vec![c.clone(), d.clone()]).unwrap();
        for row in &mut batch {
            row.status = ProbeStatus::Ready;
        }
        let last = if between { batch.pop() } else { None };
        let ready = RefCell::new(batch);
        let drained = feed.drain(
            || ready.take(),
            || {
                assert!(ready.borrow().is_empty(), "take must rearm the wake first");
                ready.borrow_mut().extend(last);
                false
            },
        );
        assert_eq!(drained, (true, true));
        assert!(feed.rows.iter().all(|v| v.status == ProbeStatus::Ready));
        assert!(ready.borrow().is_empty());
    }
}

#[test]
fn partial_delivery_then_final_wake_sanitizes_live_results() {
    let mut feed = Snapshot::default();
    let c = Volume::fast(r"C:\".into(), Kind::Fixed);
    let d = Volume::fast(r"D:\".into(), Kind::Fixed);
    let mut batch = feed.enumerate(vec![c, d]).unwrap();
    let mut first = batch.remove(0);
    first.label = Some("safe\u{2067} (X:)".into());
    first.status = ProbeStatus::Ready;
    assert_eq!(feed.drain(|| vec![first.clone()], || true), (true, false));
    assert_eq!(feed.rows[0].label, None);
    assert_eq!(feed.rows[1].status, ProbeStatus::Pending);
    batch[0].status = ProbeStatus::NotResponding;
    assert_eq!(
        feed.drain(|| std::mem::take(&mut batch), || false),
        (true, true)
    );
    assert_eq!(feed.rows[1].status, ProbeStatus::NotResponding);
}

fn mapping() -> Volume {
    let mut z = Volume::fast(r"Z:\".into(), Kind::Network);
    z.identity_confirmed = true;
    z.remote_target = Some(r"\\nas\media".into());
    z.status = ProbeStatus::Unavailable;
    z
}

#[test]
fn routine_refresh_and_unrelated_hotplug_preserve_confirmed_mapping() {
    let z = mapping();
    let mut feed = Snapshot {
        rows: vec![z.clone()],
        ..Snapshot::default()
    };
    let fast = Volume::fast(z.root.clone(), z.kind);
    for event in [
        VolumeEvent::Changed { root: None },
        VolumeEvent::Arrived {
            root: Some(r"E:\".into()),
            media: true,
            network: false,
        },
        VolumeEvent::Removed {
            root: Some(r"\\nas\media2".into()),
            media: false,
            network: true,
        },
    ] {
        feed.invalidate(&[event]);
        assert!(feed.enumerate(vec![fast.clone()]).unwrap().is_empty());
        assert_eq!(feed.rows[0], z);
    }
    feed.invalidate(&[VolumeEvent::Removed {
        root: Some(r"\\NAS\Media\".into()),
        media: false,
        network: true,
    }]);
    feed.enumerate(vec![fast.clone()]).unwrap();
    assert_eq!(feed.rows, [fast]);
}

#[test]
fn failed_enumeration_keeps_rows_and_cache_but_not_identity_after_replacement() {
    let z = mapping();
    let mut feed = Snapshot {
        rows: vec![z.clone()],
        ..Snapshot::default()
    };
    let mut saved = Vec::new();
    feed.invalidate(&[VolumeEvent::Removed {
        root: Some(r"z:\".into()),
        media: false,
        network: true,
    }]);
    for ms in [250, 500, 1000, 2000, 4000, 8000, 16000, 30000, 30000] {
        assert_eq!(feed.enumerate(vec![]), Err(Duration::from_millis(ms)));
        assert_eq!(feed.rows[0], z);
        feed.save(&mut saved, |_| panic!("failed enumeration must not write"));
    }
    let fast = Volume::fast(z.root, z.kind);
    feed.enumerate(vec![fast.clone()]).unwrap();
    assert_eq!(feed.rows, [fast]);
    feed.save(&mut saved, |_| Err(io::ErrorKind::PermissionDenied.into()));
    assert!(saved.is_empty());
    feed.save(&mut saved, |_| Ok(()));
    assert_eq!(saved.len(), 1);
    assert_eq!(feed.enumerate(vec![]), Err(Duration::from_millis(250)));
}

#[test]
fn codec_roundtrip_bounds_display_text_and_space() {
    for label in ["x".repeat(129), "a\u{202e}b".into(), "line\nbreak".into()] {
        let mut row = Volume::fast(r"D:\".into(), Kind::Fixed);
        row.label = Some(label);
        row.space = Some(Space {
            total: 10,
            available: 11,
            free: 11,
        });
        let decoded = volumes::decode_cache(&volumes::encode_cache(&[row]));
        let rows = display_rows(decoded);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].label.is_none());
        assert!(rows[0].space.is_none());
    }
    let oversized = "x".repeat(volumes::MAX_CACHE_BYTES + 1);
    assert!(volumes::decode_cache(&oversized).is_empty());
}
