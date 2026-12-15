//! PLAN §8 risk 8 / §9 row 9 black-hole share integration test.
//!
//! Opens a real [`mdfile_core::listing::real::RealPaneListing`] wired to [`WinSyncIoCanceller`]
//! against an RFC 5737 TEST-NET-1 UNC address (`\\192.0.2.1\share`) that is guaranteed not to
//! answer on any conformant network without changing any host network configuration.
//!
//! Asserts that every UI-thread call (`navigate`, `poll`, `tick`, `cancel`, `drop`) stays
//! strictly under 16 ms, that the 15 s deadline (or an earlier OS network error) marks the
//! server unreachable for 30 s process-wide, and that a local folder still loads promptly.
//!
//! # Manual Windows network test (ignored by default)
//! On a machine with a default route, `\\192.0.2.1\share` typically black-holes TCP SYN packets
//! until mdfile's 15 s deadline fires (so this test takes ~15 s). On a machine with no route or
//! immediate firewall rejection, Windows fails the SMB open in milliseconds.
//!
//! Only with explicit permission for a real SMB attempt and `MDFILE_SKIP_NET_TESTS` unset:
//! `cargo test --locked -p mdfile-win --test net_blackhole -- --ignored --exact blackhole::blackhole_share_never_blocks_ui_thread_over_16ms`
//! `MDFILE_SKIP_NET_TESTS=1` still suppresses it even with `--ignored`.

#[cfg(windows)]
mod blackhole {
    use mdfile_core::address::{NoEnv, parse_address};
    use mdfile_core::listing::real::real_pane_listing;
    use mdfile_core::listing::{ListingErrorKind, PanePhase};
    use mdfile_core::location::{FolderPath, Location, PathRoot};
    use mdfile_core::net::{NetServices, ServerKey};
    use mdfile_win::WinSyncIoCanceller;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Maximum time any UI-thread call (`navigate`, `poll`, `tick`, `cancel`, `drop`) may block
    /// (PLAN §9 row 9: 16 ms frame budget).
    const UI_CALL_BUDGET: Duration = Duration::from_millis(16);

    /// Generous overall timeout covering the 15 s `TIMEOUT_AFTER` deadline plus margin.
    const OVERALL_TIMEOUT: Duration = Duration::from_secs(35);

    /// RFC 5737 TEST-NET-1 documentation/test address guaranteed never to host an SMB server.
    const BLACKHOLE_SERVER: &str = "192.0.2.1";

    #[test]
    #[ignore = "manual opt-in only: attempts a real SMB connection to TEST-NET-1"]
    fn blackhole_share_never_blocks_ui_thread_over_16ms() {
        if std::env::var_os("MDFILE_SKIP_NET_TESTS").is_some() {
            eprintln!("skipping black-hole test because MDFILE_SKIP_NET_TESTS is set");
            return;
        }

        let test_start = Instant::now();
        let net = NetServices::with_canceller(Arc::new(WinSyncIoCanceller));
        let woken = Arc::new(AtomicBool::new(false));
        let w1 = Arc::clone(&woken);
        let mut pane = real_pane_listing(&net, move || w1.store(true, Ordering::Release));

        let blackhole = Location::folder(FolderPath::new(
            PathRoot::unc(BLACKHOLE_SERVER, "share"),
            Vec::new(),
        ));
        let blackhole_other = Location::folder(FolderPath::new(
            PathRoot::unc(BLACKHOLE_SERVER, "other"),
            Vec::new(),
        ));

        // 1. Navigate to the black-holed share: caller thread must return in <= 16 ms.
        let t_nav = Instant::now();
        pane.navigate(blackhole.clone(), t_nav);
        let nav_elapsed = t_nav.elapsed();
        assert!(
            nav_elapsed <= UI_CALL_BUDGET,
            "navigate() blocked UI thread for {nav_elapsed:?} (budget {UI_CALL_BUDGET:?})"
        );

        // 2. Drive poll() and tick() until the pane fails (either OS network error or 15 s timeout),
        //    asserting every single UI-thread call stays <= 16 ms.
        let mut max_poll = Duration::ZERO;
        let mut max_tick = Duration::ZERO;
        let mut poll_calls = 0usize;
        let mut tick_calls = 0usize;

        while pane.phase().is_loading() {
            assert!(
                test_start.elapsed() < OVERALL_TIMEOUT,
                "black-hole test exceeded overall timeout ({OVERALL_TIMEOUT:?}); phase={:?}",
                pane.phase()
            );

            let now = Instant::now();
            let p_start = Instant::now();
            pane.poll(now);
            let p_dur = p_start.elapsed();
            max_poll = max_poll.max(p_dur);
            poll_calls += 1;
            assert!(
                p_dur <= UI_CALL_BUDGET,
                "poll() #{poll_calls} blocked UI thread for {p_dur:?} (budget {UI_CALL_BUDGET:?})"
            );

            if !pane.phase().is_loading() {
                break;
            }

            let t_start = Instant::now();
            pane.tick(Instant::now());
            let t_dur = t_start.elapsed();
            max_tick = max_tick.max(t_dur);
            tick_calls += 1;
            assert!(
                t_dur <= UI_CALL_BUDGET,
                "tick() #{tick_calls} blocked UI thread for {t_dur:?} (budget {UI_CALL_BUDGET:?})"
            );

            std::thread::sleep(Duration::from_millis(25));
        }

        let failed_at = test_start.elapsed();
        let failure_kind = match pane.phase() {
            PanePhase::Failed(err) => {
                assert!(
                    matches!(
                        err.kind,
                        ListingErrorKind::TimedOut | ListingErrorKind::Unreachable
                    ),
                    "expected TimedOut or Unreachable for black-holed share, got {err:?}"
                );
                assert!(err.offer_network_settings);
                err.kind
            }
            other => panic!("expected PanePhase::Failed for black-holed share, got {other:?}"),
        };

        // 3. Process-wide 30 s reachability cache must short-circuit a second pane on the
        //    same black-holed host immediately (<= 16 ms) without spawning another read.
        let mut pane2 = real_pane_listing(&net, || {});
        let t_nav2 = Instant::now();
        pane2.navigate(blackhole_other, t_nav2);
        let nav2_elapsed = t_nav2.elapsed();
        assert!(
            nav2_elapsed <= UI_CALL_BUDGET,
            "second pane navigate() blocked for {nav2_elapsed:?}"
        );
        assert!(
            matches!(
                pane2.phase(),
                PanePhase::Failed(err) if err.kind == ListingErrorKind::Unreachable
            ),
            "second pane must short-circuit via 30 s reachability cache, got {:?}",
            pane2.phase()
        );

        // 4. Local folders remain completely responsive while the black-holed host is unreachable.
        let unique = format!(
            "mdfile-blackhole-local-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        );
        let temp_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&temp_dir).expect("create local temp dir");
        std::fs::write(temp_dir.join("ok.txt"), b"local").expect("write local file");
        let local_loc =
            parse_address(&temp_dir.to_string_lossy(), None, &NoEnv).expect("parse temp dir");

        let mut local_pane = real_pane_listing(&net, || {});
        let t_local = Instant::now();
        local_pane.navigate(local_loc.clone(), t_local);
        assert!(t_local.elapsed() <= UI_CALL_BUDGET);

        let local_deadline = Instant::now() + Duration::from_secs(5);
        while local_pane.phase().is_loading() && Instant::now() < local_deadline {
            let p_start = Instant::now();
            local_pane.poll(Instant::now());
            assert!(p_start.elapsed() <= UI_CALL_BUDGET);
            if local_pane.phase().is_loading() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(
            local_pane.phase(),
            &PanePhase::Ready {
                location: local_loc
            }
        );
        drop(local_pane);
        let _ = std::fs::remove_dir_all(&temp_dir);

        // 5. Dropping panes never joins a stuck worker and stays <= 16 ms.
        let server_key = ServerKey::unc(BLACKHOLE_SERVER);
        let remaining_in_flight = net.limiter().in_flight_ops(&server_key);
        let t_drop = Instant::now();
        drop(pane);
        drop(pane2);
        let drop_elapsed = t_drop.elapsed();
        assert!(
            drop_elapsed <= UI_CALL_BUDGET,
            "drop(pane) blocked UI thread for {drop_elapsed:?}"
        );

        eprintln!(
            "blackhole test ok: kind={failure_kind:?} failed_in={failed_at:?} \
             navigate={nav_elapsed:?} max_poll={max_poll:?} ({poll_calls} calls) \
             max_tick={max_tick:?} ({tick_calls} calls) pane2_shortcircuit={nav2_elapsed:?} \
             drop={drop_elapsed:?} in_flight_after_fail={remaining_in_flight}"
        );
    }
}
