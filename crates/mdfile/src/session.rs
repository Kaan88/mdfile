//! Window placement and the complete ordered tab strip. See docs/M2-TAB-RESTORE.md.
use crate::{app::Msg, navigation};
use mdfile_core::{
    listing::{Generation, PanePhase, real::RealPaneListing},
    location::Location,
    session::Store,
    state::{TabDescriptor, TabId, WindowState as Tabs},
    trace::StartupTrace,
};
use mdshared_ui::{
    host::Cx,
    window_state::{Saver, WindowState},
};
use std::{collections::BTreeMap, path::Path, time::Duration};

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
    // Home/CLI loads and disconnected visits can own a pane before Ready.
    // Hold the last good descriptor even across reorders and tab switches.
    deferred: BTreeMap<TabId, TabDescriptor>,
    state_enabled: bool,
    place: Saver,
    trace: bool,
    trace_first_visit: bool,
}

impl Session {
    #[cfg(test)]
    pub(crate) fn test_store(&mut self) -> &mut Option<Store> {
        &mut self.store
    }

    pub fn open(cx: &mut Cx<'_, Msg>, trace: &mut StartupTrace) -> Self {
        let enabled = std::env::var_os("MDFILE_SESSION_TRACE").as_deref() == Some("1".as_ref());
        let mut session = Self {
            trace: enabled,
            trace_first_visit: enabled,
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
    pub fn restore(
        &mut self,
        window: &mut Tabs,
        explicit: Option<&Path>,
        base: &Location,
    ) -> Result<(), ()> {
        let saved = self.store.as_ref().map(Store::session);
        let tabs = saved.map_or(&[][..], |s| s.tabs());
        let active = saved.map_or(0, |s| s.active_index());
        let folder = match explicit {
            Some(path) => navigation::start_folder(path),
            // Keep the M1 disabled/failed-open fallback. A new writable
            // profile with no saved visits starts on Home.
            None if saved.is_none() => base.as_folder().cloned(),
            None => None,
        };
        let invalid = explicit.is_some() && folder.is_none();
        let error_home = invalid.then_some(TabDescriptor::Home);
        window.restore_tabs(
            tabs.iter().cloned().chain(error_home),
            if invalid { tabs.len() } else { active },
            folder,
        );
        if self.trace {
            eprintln!(
                "mdfile: tabs={} active={} home={}",
                window.tabs().len(),
                window.active_index(),
                window.active_tab().active_pane().unwrap().descriptor == TabDescriptor::Home
            );
        }
        if invalid {
            return Err(());
        }
        if saved.is_some() && explicit.is_some() {
            // Don't persist a CLI file or failed folder as a good visit.
            // Until Ready an intervening strip edit can save its slot as Home.
            self.deferred
                .insert(window.active_tab().id(), TabDescriptor::Home);
        } else if tabs.is_empty() && saved.is_some() {
            self.capture(window);
        }
        Ok(())
    }

    pub fn trace_listing(&self, tab: &mdfile_core::session::Tab) {
        if self.trace {
            eprintln!("mdfile: listing folder={}", tab.folder);
        }
    }

    pub fn defer(&mut self, window: &Tabs) {
        if self.store.is_some() {
            let tab = window.active_tab();
            self.deferred
                .entry(tab.id())
                .or_insert_with(|| tab.active_pane().unwrap().descriptor.clone());
        }
    }

    pub fn ready(&mut self, window: &Tabs, changed: bool) {
        if self.deferred.remove(&window.active_tab().id()).is_some() || changed {
            self.capture(window);
        }
    }

    pub fn capture(&mut self, window: &Tabs) {
        let Some(store) = &mut self.store else { return };
        self.deferred
            .retain(|id, _| window.tabs().iter().any(|tab| tab.id() == *id));
        let tabs: Vec<_> = window
            .tabs()
            .iter()
            .map(|tab| {
                self.deferred
                    .get(&tab.id())
                    .unwrap_or(&tab.active_pane().unwrap().descriptor)
                    .clone()
            })
            .collect();
        if let Err(e) = store.set_tabs(&tabs, window.active_index()) {
            self.queue_failed("session", e);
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
}
