//! M1 bridge between the process store and the single window's placement
//! and committed visit. See docs/M1-SESSION.md for startup and error policy.
use crate::{app::Msg, navigation};
use mdfile_core::{
    listing::{Generation, PanePhase, real::RealPaneListing},
    location::{FolderPath, Location},
    session::{Start, Store, Tab, WindowSession},
    trace::StartupTrace,
};
use mdshared_ui::{
    host::Cx,
    window_state::{Saver, WindowState},
};
use std::{path::Path, time::Duration};

const STARTUP_WAIT: Duration = Duration::from_millis(10);
const CLOSE_WAIT: Duration = Duration::from_millis(200);

/// Lexical only. Other letters could be mapped; determining that at startup
/// would itself require a drive probe. Reject device and verbatim paths too.
#[cfg(windows)]
pub(crate) fn on_system_drive(path: &Path, system_root: Option<&Path>) -> bool {
    use std::path::{Component, Prefix};
    fn drive(path: &Path) -> Option<u8> {
        let Component::Prefix(prefix) = path.components().next()? else {
            return None;
        };
        match prefix.kind() {
            Prefix::Disk(letter) if path.is_absolute() => Some(letter),
            _ => None,
        }
    }
    drive(path).is_some_and(|letter| system_root.and_then(drive) == Some(letter))
}

#[derive(Default)]
pub struct Session {
    store: Option<Store>,
    #[cfg(feature = "measure-m1")]
    open_error: Option<std::io::Error>,
    #[cfg(feature = "measure-m1")]
    setter_error: Option<std::io::Error>,
    awaiting_ready: Option<Generation>,
    state_enabled: bool,
    place: Saver,
    trace_first_visit: bool,
}

impl Session {
    #[cfg(test)]
    pub(crate) fn test_store(&mut self) -> &mut Option<Store> {
        &mut self.store
    }

    pub fn open(cx: &mut Cx<'_, Msg>, trace: &mut StartupTrace) -> Self {
        let mut session = Self {
            trace_first_visit: std::env::var_os("MDFILE_SESSION_TRACE").as_deref()
                == Some("1".as_ref()),
            ..Self::default()
        };
        if std::env::var_os("MDFILE_NO_STATE").is_some() {
            return session;
        }
        let Some(path) = mdshared_app::settings::default_settings_path("mdfile") else {
            return session;
        };
        #[cfg(windows)]
        if !on_system_drive(
            &path,
            std::env::var_os("SystemRoot").as_deref().map(Path::new),
        ) {
            return session;
        }
        session.state_enabled = true; // Details has its own file and error policy.
        let result = Store::open(
            path,
            |s| WindowState::from_setting(s).is_some(),
            STARTUP_WAIT,
        );
        trace.mark_now("settings");
        match result {
            Ok(store) => {
                if let Some(saved) = &store.snapshot().window.placement {
                    cx.restore_place(saved);
                    session.place = Saver::new().with_saved(saved);
                }
                session.store = Some(store);
            }
            Err(e) => {
                eprintln!("mdfile: session disabled: {e} ({:?})", e.kind());
                #[cfg(feature = "measure-m1")]
                {
                    session.open_error = Some(e);
                }
            }
        }
        session
    }

    pub fn state_enabled(&self) -> bool {
        self.state_enabled
    }

    pub fn retire_visit(&mut self) {
        self.awaiting_ready = None;
    }

    #[cfg(feature = "measure-m1")]
    pub fn measured_open(&self) -> std::io::Result<bool> {
        if let Some(e) = &self.open_error {
            return Err(std::io::Error::new(
                e.kind(),
                format!("session open ({STARTUP_WAIT:?} budget): {e}"),
            ));
        }
        Ok(self.store.is_some())
    }

    pub fn trace_bounds(&self, cx: &Cx<'_, Msg>) {
        if self.trace_first_visit
            && let Some(state) = mdshared_ui::window_state::capture(cx.window())
        {
            let r = state.rect;
            eprintln!("mdfile: bounds {} {} {} {}", r.x, r.y, r.w, r.h);
        }
    }

    /// Only after presentation. A saved path never enters address submission
    /// or file activation, even if what used to be a directory is now a file.
    pub fn start_folder(
        &self,
        explicit: Option<&Path>,
        base: &Location,
        pane: &mut RealPaneListing,
        now: std::time::Instant,
    ) -> Option<FolderPath> {
        let empty = WindowSession::default();
        let window = self.store.as_ref().map_or(&empty, |s| &s.snapshot().window);
        match window.start(explicit) {
            Start::Explicit(path) => navigation::start_folder(path),
            Start::Default => base.as_folder().cloned(),
            Start::Restore(tab) => {
                pane.set_sort(tab.sort, now);
                Some(tab.folder.clone())
            }
        }
    }

    /// History can commit interactive rows just as their watch disconnects.
    /// Background recovery retains the generation; navigation replaces it.
    pub fn installed(&mut self, pane: &RealPaneListing, new_visit: bool) {
        let location = match pane.phase() {
            PanePhase::Disconnected { .. } => {
                if new_visit {
                    self.awaiting_ready = Some(pane.generation());
                }
                return;
            }
            PanePhase::Ready { location } => location,
            _ => return,
        };
        let recovered = self.awaiting_ready.take() == Some(pane.generation());
        if (new_visit || recovered) && self.trace_first_visit {
            self.trace_first_visit = false;
            if let Some(view) = pane.displayed_view() {
                eprintln!(
                    "mdfile: ready folder={location} sort={:?} descending={} rows={} first={:?}",
                    view.sort.column,
                    view.sort.descending,
                    pane.row_count(),
                    pane.row(0).map(|e| e.name)
                );
            }
        }
        let Some(store) = &mut self.store else { return };
        // Until the host owns the full strip, its startup projection is
        // read-only, including subsequent navigations and sort installs.
        if !store.session().fits_single_visit() {
            return;
        }
        if !new_visit && !recovered {
            let Some(tab) = &store.snapshot().window.tab else {
                return;
            };
            if location.as_folder() != Some(&tab.folder)
                || pane
                    .displayed_view()
                    .is_none_or(|view| view.sort == tab.sort)
            {
                return;
            }
        }
        if let Err(e) = store.set_committed(Tab::committed(pane)) {
            self.queue_failed("session", e);
        }
    }

    pub fn moved(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.store.is_some() {
            // The initial presentation can still carry the pre-start host tick.
            cx.timer_at("place", self.place.changed(std::time::Instant::now()));
        }
    }

    pub fn settle(&mut self, cx: &Cx<'_, Msg>) {
        if let Some(value) = self.place.capture(cx.now(), cx.window()) {
            self.placement(value);
        }
    }

    fn placement(&mut self, value: String) {
        if let Some(store) = &mut self.store
            && let Err(e) = store.set_placement(value)
        {
            self.queue_failed("placement", e);
        }
    }

    fn queue_failed(&mut self, field: &str, error: std::io::Error) {
        eprintln!("mdfile: cannot queue {field}: {error}");
        #[cfg(feature = "measure-m1")]
        self.setter_error.get_or_insert_with(|| {
            std::io::Error::new(error.kind(), format!("cannot queue {field}: {error}"))
        });
    }

    // A rejected setter never reaches the worker. Drain it regardless, then
    // check the latch, including placement captured during close itself.
    #[cfg(feature = "measure-m1")]
    pub fn measured_close(&mut self, shutdown: std::io::Result<()>) -> std::io::Result<()> {
        if let Some(error) = self.setter_error.take() {
            if let Err(other) = shutdown {
                return Err(std::io::Error::new(
                    error.kind(),
                    format!("{error}; shutdown: {other}"),
                ));
            }
            return Err(error);
        }
        shutdown
    }

    pub fn close(&mut self, cx: &Cx<'_, Msg>, presented: bool) -> std::io::Result<()> {
        if presented
            && self.store.is_some()
            && let Some(value) = self.place.capture_now(cx.window())
        {
            self.placement(value);
        }
        if let Some(store) = self.store.take() {
            store.shutdown(CLOSE_WAIT)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdfile_core::{
        listing::{Column, Sort, real::real_pane_listing},
        net::NetServices,
    };
    use std::{fs, sync::mpsc, time::Instant};

    #[cfg(feature = "measure-m1")]
    #[test]
    fn measured_close_rejects_setter_failures_even_if_writer_succeeded() {
        for field in ["session", "placement"] {
            let mut s = Session::default();
            s.queue_failed(field, std::io::ErrorKind::InvalidInput.into());
            s.queue_failed("placement", std::io::ErrorKind::BrokenPipe.into());
            let error = s.measured_close(Ok(())).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains(field));
        }
    }

    #[cfg(feature = "measure-m1")]
    #[test]
    fn measurement_preserves_open_timeout_instead_of_reporting_disabled_defaults() {
        let s = Session {
            state_enabled: true,
            open_error: Some(std::io::ErrorKind::TimedOut.into()),
            ..Default::default()
        };
        let err = s.measured_open().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("session open"));
    }

    #[cfg(windows)]
    #[test]
    fn startup_only_admits_ordinary_system_drive_paths_without_probing() {
        let root = Some(Path::new(r"C:\Windows"));
        assert!(on_system_drive(
            Path::new(r"c:\fixture\mdfile\settings.ini"),
            root
        ));
        for path in [
            r"\\server\share\settings.ini",
            "//server/share/settings.ini",
            r"\\?\UNC\server\share\settings.ini",
            r"\\?\C:\fixture\settings.ini",
            r"\\.\C:\fixture\settings.ini",
            r"Z:\mapped\settings.ini",
            r"C:relative\settings.ini",
            r"\settings.ini",
        ] {
            assert!(!on_system_drive(Path::new(path), root), "{path}");
        }
        assert!(!on_system_drive(Path::new(r"C:\settings.ini"), None));
    }

    fn finish(pane: &mut RealPaneListing, events: &mpsc::Receiver<()>) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            pane.poll(Instant::now());
            if !pane.phase().is_loading() && !pane.view_pending() {
                return;
            }
            assert!(Instant::now() < end);
            let until = pane.next_deadline().unwrap_or(end).min(end);
            let _ = events.recv_timeout(until.saturating_duration_since(Instant::now()));
        }
    }

    #[test]
    fn single_pane_ready_preserves_richer_sessions_across_placement_saves() {
        use mdfile_core::{session::View, state::TabDescriptor};
        let root = std::env::temp_dir().join(format!("mdfile-host-tabs-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let folder = root.join("listing");
        fs::create_dir(&folder).unwrap();
        let base = navigation::start_folder(&folder).unwrap();
        let budget = Duration::from_secs(5);
        let (wake, events) = mpsc::sync_channel(1);
        let mut pane = real_pane_listing(&NetServices::default(), move || {
            let _ = wake.try_send(());
        });
        let visit = |view| {
            TabDescriptor::Folder(Tab {
                folder: base.clone(),
                sort: Sort::DEFAULT,
                view,
            })
        };
        for (i, tabs) in [
            vec![TabDescriptor::Home, visit(View::Details)],
            vec![TabDescriptor::Home],
            vec![visit(View::Grid)],
            vec![visit(View::Tree)],
        ]
        .into_iter()
        .enumerate()
        {
            let path = root.join(format!("settings-{i}.ini"));
            let open = || Store::open(path.clone(), |s| s == "normal", budget).unwrap();
            let mut seed = open();
            let active = tabs.len() - 1;
            seed.set_tabs(&tabs, active).unwrap();
            seed.shutdown(budget).unwrap();
            let mut session = Session {
                store: Some(open()),
                ..Default::default()
            };
            let target = session
                .start_folder(None, &base.clone().into(), &mut pane, Instant::now())
                .unwrap();
            pane.navigate(target.into(), Instant::now());
            finish(&mut pane, &events);
            assert!(matches!(pane.phase(), PanePhase::Ready { .. }));
            session.installed(&pane, true);
            assert_eq!(session.store.as_ref().unwrap().session().tabs(), tabs);
            pane.toggle_sort(Column::Size, Instant::now());
            finish(&mut pane, &events);
            session.installed(&pane, false);
            session.placement("normal".into());
            session.store.take().unwrap().shutdown(budget).unwrap();
            let reopened = open();
            assert_eq!(reopened.session().tabs(), tabs);
            assert_eq!(reopened.session().active_index(), active);
            assert_eq!(
                reopened.snapshot().window.placement.as_deref(),
                Some("normal")
            );
            reopened.shutdown(budget).unwrap();
        }
        drop(pane);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_installed_sorts_and_successful_visits_reach_disk() {
        let root = std::env::temp_dir().join(format!("mdfile-host-session-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("settings.ini");
        let folder = root.join("listing");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a"), b"small").unwrap();
        fs::write(folder.join("b"), b"much larger").unwrap();
        let base = navigation::start_folder(&folder).unwrap();
        let budget = Duration::from_secs(5);
        let open = || Store::open(path.clone(), |_| false, budget).unwrap();
        let mut session = Session {
            store: Some(open()),
            ..Session::default()
        };
        let (wake, events) = mpsc::sync_channel(1);
        let mut pane = real_pane_listing(&NetServices::default(), move || {
            let _ = wake.try_send(());
        });
        let finish = |pane: &mut RealPaneListing| finish(pane, &events);
        pane.navigate(base.clone().into(), Instant::now());
        finish(&mut pane);
        session.installed(&pane, true);
        let sorted = Sort {
            column: Column::Size,
            descending: true,
        };
        pane.set_sort(sorted, Instant::now());
        session.installed(&pane, false);
        let saved = |session: &Session| {
            session
                .store
                .as_ref()
                .unwrap()
                .snapshot()
                .window
                .tab
                .clone()
                .unwrap()
        };
        assert_eq!(saved(&session).sort, Sort::DEFAULT);
        finish(&mut pane);
        session.installed(&pane, false);
        assert_eq!(saved(&session).sort, sorted);
        pane.navigate(base.join_segment("missing").into(), Instant::now());
        finish(&mut pane);
        assert!(matches!(pane.phase(), PanePhase::Failed(_)));
        session.installed(&pane, false);
        drop(pane);
        session.store.take().unwrap().shutdown(budget).unwrap();
        let reopened = open();
        let tab = reopened.snapshot().window.tab.as_ref().unwrap();
        assert_eq!((&tab.folder, tab.sort), (&base, sorted));
        reopened.shutdown(budget).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
