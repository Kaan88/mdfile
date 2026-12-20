//! Instrumented host only. All timestamps use the process creation origin.
mod request;
#[cfg(test)]
mod tests;

use crate::details::Details;
use mdfile_core::{
    listing::{
        Column, FolderWatcher, Generation, PaneListing, PanePhase, Reachability,
        real::{RealFolderReader, RealPaneListing},
    },
    trace::StartupTrace,
};
use mdshared_ui::host::Presented;
use request::{Request, State};
use serde::Serialize;
use serde_json::json;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct Paint {
    pub rows: usize,
    pub complete: bool,
    pub drawn: usize,
    pub files: usize,
    pub offset: f32,
}

#[derive(Clone, Copy, Debug)]
struct Draw {
    frame: u64,
    start: Instant,
    paint: Option<Paint>,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Mark {
    frame: u64,
    ms: f64,
    rows: usize,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Interval {
    start_ms: f64,
    end_ms: f64,
    duration_ms: f64,
}

impl Interval {
    fn between(origin: Instant, start: Instant, end: Instant) -> Self {
        let ms = |elapsed: Duration| elapsed.as_secs_f64() * 1000.;
        Self {
            start_ms: ms(start.duration_since(origin)),
            end_ms: ms(end.duration_since(origin)),
            duration_ms: ms(end.duration_since(start)),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct Scroll {
    accessibility_tree_calls: usize,
    start_ms: f64,
    end_ms: f64,
    moved_frames: usize,
    attempts_ms: Vec<Option<f64>>,
    drawn_rows: usize,
    file_rows: usize,
    min_file_rows: Option<usize>,
    #[serde(skip)]
    top: f32,
    #[serde(skip)]
    down: bool,
    #[serde(skip)]
    pending: Option<(u64, f32)>,
    #[serde(skip)]
    last_visible: Option<f32>,
}

impl Scroll {
    fn record(&mut self, attempt: Option<(Paint, Duration)>) -> io::Result<()> {
        let Some((paint, elapsed)) = attempt else {
            self.attempts_ms.push(None);
            return Ok(());
        };
        if !paint.complete || paint.files == 0 || paint.files != paint.drawn {
            return Err(io::Error::other("scroll outside file rows"));
        }
        if self.last_visible.replace(paint.offset) == Some(paint.offset) {
            return Err(io::Error::other("unchanged visible scroll offset"));
        }
        self.moved_frames += 1;
        self.file_rows += paint.files;
        self.drawn_rows += paint.drawn;
        self.min_file_rows = Some(self.min_file_rows.unwrap_or(usize::MAX).min(paint.files));
        self.attempts_ms
            .push(Some((elapsed.as_secs_f64() * 1e6).round() / 1000.));
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    client: Option<Client>,
    tree_calls: usize,
    request: Request,
    workers: (bool, bool),
    preflight: Interval,
    post_present_checks: Option<Interval>,
    origin: Instant,
    pub dir: PathBuf,
    pub generation: Option<Generation>,
    draw: Option<Draw>,
    first: u64,
    usable: Option<Mark>,
    complete: Option<Mark>,
    scroll: Option<Scroll>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Client {
    pub logical_size: (f32, f32),
    pub sidebar_width: f32,
    pub painted_pins: usize,
    pub scale: f32,
    pub dark: bool,
    pub background: bool,
    pub a11y_compiled: bool,
}

pub enum Next {
    Wait,
    Redraw,
    Finish,
}

impl Session {
    pub fn parse(args: &[OsString], json: &str, origin: Instant) -> Result<Self, String> {
        let start = Instant::now();
        let request = Request::decode(args, json)?;
        let profile = PathBuf::from(std::env::var_os("APPDATA").ok_or("missing profile")?);
        let dir = profile.parent().ok_or("invalid profile")?.to_path_buf();
        if !cfg!(windows)
            || ["APPDATA", "LOCALAPPDATA", "USERPROFILE"]
                .iter()
                .any(|k| std::env::var_os(k).as_deref() != Some(dir.join("profile").as_os_str()))
        {
            return Err("requires isolated Windows runner profile".into());
        }
        if request.state == State::Empty {
            check_profile(
                &profile,
                std::env::var_os("SystemRoot").map(PathBuf::from).as_deref(),
                mdshared_app::settings::default_settings_path("mdfile").as_deref(),
                std::env::var_os("MDFILE_NO_STATE").is_some(),
            )?;
            if request.directory().map_err(|e| e.to_string())? != dir {
                return Err("wrong state directory".into());
            }
        }
        Ok(Self::new(
            request,
            origin,
            dir,
            Interval::between(origin, start, Instant::now()),
        ))
    }

    fn new(request: Request, origin: Instant, dir: PathBuf, preflight: Interval) -> Self {
        Self {
            client: None,
            tree_calls: 0,
            request,
            workers: (false, false),
            preflight,
            post_present_checks: None,
            origin,
            dir,
            generation: None,
            draw: None,
            first: 0,
            usable: None,
            complete: None,
            scroll: None,
        }
    }

    pub fn fixture(&self) -> PathBuf {
        self.request.fixture.clone().into()
    }

    // The runner verifies this fixed drive before launch. Without a live
    // volume feed, DriveMap would give even this local scan a remote budget.
    pub fn classifier(&self) -> mdfile_core::net::MappedDriveTable {
        let table = mdfile_core::net::MappedDriveTable::new();
        let fixture = self.request.fixture.as_bytes()[0].to_ascii_uppercase();
        for letter in b'A'..=b'Z' {
            if letter != fixture {
                table.set_remote_unknown(char::from(letter));
            }
        }
        table
    }

    pub fn with_state(&self) -> bool {
        self.request.state == State::Empty
    }

    pub fn workers(&mut self, session_open: bool, widths_started: bool) -> io::Result<()> {
        self.workers = (session_open, widths_started);
        if self.workers != (self.with_state(), self.with_state()) {
            return Err(io::Error::other(
                "unexpected session or Details worker state",
            ));
        }
        Ok(())
    }

    pub fn observe_client(&mut self, client: Client) -> io::Result<()> {
        if client.sidebar_width != 240. || client.painted_pins != 7 {
            return Err(io::Error::other(format!(
                "incomplete sidebar: width {}, fully painted pins {}",
                client.sidebar_width, client.painted_pins
            )));
        }
        if *self.client.get_or_insert(client) != client {
            return Err(io::Error::other("measurement client conditions changed"));
        }
        Ok(())
    }

    #[cfg(feature = "a11y")]
    pub fn accessibility_tree(&mut self) {
        self.tree_calls += 1;
        if let Some(scroll) = &mut self.scroll {
            scroll.accessibility_tree_calls += 1;
        }
    }

    pub fn first_visible(&mut self, frame: u64) -> io::Result<()> {
        let start = Instant::now();
        if self.draw.is_none_or(|d| d.frame != frame)
            || (!self.with_state() && self.request.directory()? != self.dir)
        {
            return Err(io::Error::other("unmatched first presentation"));
        }
        self.request.check_fixture(&self.dir)?;
        self.post_present_checks = Some(Interval::between(self.origin, start, Instant::now()));
        self.first = frame;
        Ok(())
    }

    pub fn idle_deadline(&self) -> Instant {
        self.origin + Duration::from_millis(3500)
    }

    pub fn idle_done(&self, now: Instant) -> bool {
        self.complete.is_some() && self.scroll.is_none() && now >= self.idle_deadline()
    }

    fn check(
        &self,
        pane: &PaneListing<RealFolderReader, impl FolderWatcher, impl Reachability>,
    ) -> io::Result<()> {
        if pane.had_item_error() {
            return Err(io::Error::other("item error during measured read"));
        }
        if pane.invalidated_or_replaced()
            || (self.complete.is_some() || matches!(pane.phase(), PanePhase::Ready { .. }))
                && pane.active_read_id().is_some()
        {
            return Err(io::Error::other("listing refreshed during measurement"));
        }
        if Some(pane.generation()) != self.generation
            || pane.is_showing_previous()
            || pane.view_error().is_some()
            || pane.refresh_error().is_some()
            || pane.view_pending()
            || pane.sort().column != Column::Name
            || pane.sort().descending
            || !pane.filter().is_empty()
        {
            return Err(io::Error::other("unexpected navigation or view"));
        }
        match pane.phase() {
            PanePhase::Ready { .. }
                if pane.row_count() == self.request.expected
                    && pane.total_entries() == self.request.expected
                    && pane.listing().is_some() =>
            {
                Ok(())
            }
            PanePhase::Loading { .. } | PanePhase::Streaming { .. }
                if self.complete.is_none() && pane.row_count() <= self.request.expected =>
            {
                Ok(())
            }
            _ => Err(io::Error::other("failed listing or wrong entry count")),
        }
    }

    pub fn drawn(&mut self, frame: u64, start: Instant, paint: Option<Paint>) {
        self.draw = Some(Draw {
            frame,
            start,
            paint,
        });
    }

    fn rows_presented(&mut self, frame: u64, at: Instant, visible: bool) {
        if !visible || self.complete.is_some() || frame <= self.first {
            return;
        }
        if let Some(paint) = self.draw.filter(|d| d.frame == frame).and_then(|d| d.paint) {
            // Keep the same precision as scroll.start_ms, even on the same callback.
            let ms = (at - self.origin).as_secs_f64() * 1000.;
            let mark = Mark {
                frame,
                ms,
                rows: paint.rows,
            };
            self.usable.get_or_insert(mark);
            if paint.complete {
                self.complete = Some(mark);
            }
        }
    }

    pub fn presented(
        &mut self,
        report: &Presented,
        next: u64,
        pane: &mut RealPaneListing,
        details: &mut Details,
    ) -> io::Result<Next> {
        self.check(pane)?;
        let visible = report.on_screen && report.ok;
        self.rows_presented(report.frame, report.at, visible);
        if self.complete.is_none() {
            return Ok(Next::Wait);
        }
        if !matches!(self.request.mode.as_str(), "scroll" | "smoke") {
            return Ok(if self.idle_done(report.at) {
                Next::Finish
            } else {
                Next::Wait
            });
        }
        if self.scroll.is_none() {
            let top = details
                .position_files(pane)
                .ok_or_else(|| io::Error::other("too few files"))?;
            self.scroll = Some(Scroll {
                top,
                down: true,
                start_ms: self.origin.elapsed().as_secs_f64() * 1000.,
                ..Default::default()
            });
        }
        let scroll = self.scroll.as_mut().unwrap();
        if let Some((frame, offset)) = scroll.pending {
            if report.repeat {
                return Ok(Next::Wait);
            }
            if frame != report.frame {
                return Err(io::Error::other("lost wheel frame"));
            }
            let attempt = if visible {
                let (draw, paint) = self
                    .draw
                    .filter(|d| d.frame == frame)
                    .and_then(|d| d.paint.map(|p| (d, p)))
                    .filter(|(_, p)| p.offset == offset)
                    .ok_or_else(|| io::Error::other("unmatched wheel draw"))?;
                Some((paint, report.at - draw.start))
            } else {
                None
            };
            scroll.record(attempt)?;
            scroll.end_ms = (report.at - self.origin).as_secs_f64() * 1000.;
            if scroll.end_ms - scroll.start_ms >= 3000. {
                return Ok(Next::Finish);
            }
        }
        let offset = details
            .wheel_step(pane, scroll.top, &mut scroll.down, Instant::now())
            .ok_or_else(|| io::Error::other("wheel did not move"))?;
        scroll.pending = Some((next, offset));
        Ok(Next::Redraw)
    }

    pub fn finish(
        &self,
        trace: &StartupTrace,
        pane: &PaneListing<RealFolderReader, impl FolderWatcher, impl Reachability>,
    ) -> io::Result<()> {
        self.check(pane)?;
        if !pane.has_active_local_watch() {
            return Err(io::Error::other(format!(
                "expected active local watch at finish, got {:?}",
                pane.watch_status()
            )));
        }
        self.write_result(trace)
    }

    fn write_result(&self, trace: &StartupTrace) -> io::Result<()> {
        let complete = self
            .complete
            .ok_or_else(|| io::Error::other("no complete frame"))?;
        let usable = self
            .usable
            .ok_or_else(|| io::Error::other("no usable frame"))?;
        let startup: serde_json::Value = serde_json::from_str(&trace.format_json())?;
        let mut result = json!({
            "preflight": self.preflight,
            "final_watch": "active_local",
            "post_present_checks": self.post_present_checks.ok_or_else(|| io::Error::other("missing post-present checks"))?,
            "state":self.request.state, "session_open":self.workers.0, "widths_started":self.workers.1,
            "client": self.client.ok_or_else(|| io::Error::other("missing client conditions"))?,
            "accessibility_tree_calls":self.tree_calls,
            "schema":"mdfile-m1-v1", "status":"ok", "id":self.request.id, "mode":self.request.mode,
            "startup":startup, "first_frame":self.first, "usable":usable, "complete":complete
        });
        result["usable"]["kind"] = if usable.frame == complete.frame {
            "complete"
        } else {
            "streamed"
        }
        .into();
        if let Some(scroll) = &self.scroll {
            result["scroll"] = serde_json::to_value(scroll)?;
        }
        let mut file = File::create_new(self.dir.join("result.json"))?;
        writeln!(file, "{result}")?;
        file.flush()
    }
}

fn check_profile(
    profile: &std::path::Path,
    root: Option<&std::path::Path>,
    settings: Option<&std::path::Path>,
    disabled: bool,
) -> Result<(), String> {
    if disabled {
        return Err("MDFILE_NO_STATE conflicts with empty-state measurement".into());
    }
    #[cfg(windows)]
    let system = crate::session::on_system_drive(profile, root);
    #[cfg(not(windows))]
    let system = {
        let _ = root;
        false
    };
    if !system {
        return Err("expected system-drive measurement profile".into());
    }
    if settings != Some(profile.join("mdfile/settings.ini").as_path()) {
        return Err("unexpected settings path".into());
    }
    Ok(())
}
