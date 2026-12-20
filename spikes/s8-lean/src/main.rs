//! Spike S8, the lean baseline: `app_skeleton` (toolkit commit 745a073) with a folder listed by
//! `dirlist` in a plain rows view. Throwaway code.
//!
//! Marks (ms since the process was created, see `sys::process_start`):
//! `main`, `window` (App::start: window exists, hidden), `first_draw`, `first_present` (first
//! frame the host reports ok and on screen), `read_start` (the folder read starts: only after
//! the first frame, as PLAN section 1's start rule asks), `read_done` (the worker finished, read
//! completion stamped on the worker), `list_ready` (the entries went into the Listing), `list_present` (first
//! frame shown after that). The frame numbers of `first_present` and `list_present` are kept
//! too, so "the list is in the frame after the first" is checked by number, not by time.
//!
//! A run is complete only when the listing arrived, was shown, memory was sampled at
//! `--mem-secs` and again after the list was shown, and the scripted scroll ran. Anything else
//! ends the run with `"status"` other than `"ok"` and a non-zero exit code: a folder that cannot
//! be read, an entry count that differs from `--expect`, or `--timeout-secs` passing first.
//!
//! `s8-lean --dir PATH [--expect N] [--label TEXT] [--scroll-secs N] [--mem-secs N]
//!  [--timeout-secs N] [--no-scroll]`

use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use mdshared_app::dirlist::{Entry, FolderRead, Kind, Listing};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{self, App, Config, Cx, Event, Presented};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

const ROW_H: f32 = 22.0;
const HEAD_H: f32 = 36.0;
/// Memory is read a second time this long after the list is first shown.
const MEM_AFTER_LIST: Duration = Duration::from_secs(1);
const MEMORY_TOLERANCE_MS: f64 = 100.0;
const MAX_SCROLL_MISS_PERCENT: u64 = 1;

/// The process's exit code, set by `finish`: 0 only for a complete run, 5 when the loop ended
/// without `finish` (no JSON line was printed then).
static EXIT: AtomicI32 = AtomicI32::new(5);

enum Msg {
    Listed,
}

/// How a run ended. Only `Ok` is a valid sample.
enum Status {
    Ok,
    /// The folder could not be opened, or the read could not start.
    ReadError(String),
    /// The read gave a different number of entries than `--expect`.
    CountMismatch { got: usize, want: usize },
    /// `--timeout-secs` passed while waiting for the named stage.
    Timeout(&'static str),
    /// The window was closed before the run ended.
    Closed,
    ClockError,
    MemoryError(&'static str),
    PresentError(&'static str),
}

impl Status {
    fn code(&self) -> i32 {
        match self {
            Status::Ok => 0,
            Status::ReadError(_) => 1,
            Status::CountMismatch { .. } => 2,
            Status::Timeout(_) => 3,
            Status::Closed => 4,
            Status::ClockError => 6,
            Status::MemoryError(_) => 7,
            Status::PresentError(_) => 8,
        }
    }
    fn name(&self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::ReadError(_) => "read_error",
            Status::CountMismatch { .. } => "count_mismatch",
            Status::Timeout(_) => "timeout",
            Status::Closed => "closed",
            Status::ClockError => "clock_error",
            Status::MemoryError(_) => "memory_error",
            Status::PresentError(_) => "present_error",
        }
    }
    fn detail(&self) -> Option<String> {
        match self {
            Status::Ok | Status::Closed => None,
            Status::ReadError(e) => Some(e.clone()),
            Status::CountMismatch { got, want } => Some(format!("read {got} entries, expected {want}")),
            Status::Timeout(stage) => Some(format!("timed out waiting for {stage}")),
            Status::ClockError => Some("could not align the process creation clock".into()),
            Status::MemoryError(sample) => Some(format!("memory counters unavailable for {sample}")),
            Status::PresentError(detail) => Some((*detail).into()),
        }
    }
}

#[derive(Default)]
struct Marks {
    main: f64,
    window: Option<f64>,
    first_draw: Option<f64>,
    first_present: Option<f64>,
    first_present_any: Option<f64>,
    read_start: Option<f64>,
    read_done: Option<f64>,
    list_ready: Option<f64>,
    list_present: Option<f64>,
    /// From the UI's call to start the read to the worker's wake, including thread launch.
    read_ms: Option<f64>,
    /// The worker finishing to the UI thread getting the message.
    deliver_ms: Option<f64>,
    /// `Listing::set_entries` alone (sort, keys, index), on the UI thread.
    set_entries_ms: Option<f64>,
}

#[derive(Default)]
struct Frames {
    /// The number of the first frame shown on screen.
    first_present: Option<u64>,
    /// The number of the frame the entries were asked to be drawn in (`Cx::next_frame`).
    list_requested: Option<u64>,
    /// The number of the first frame shown on screen at or after `list_requested`.
    list_present: Option<u64>,
}

struct Mem {
    at_ms: f64,
    timing: Option<&'static str>,
    values: Vec<(&'static str, u64)>,
}

struct Draw {
    started: Instant,
    folder_rows: u64,
    file_rows: u64,
}

struct Scroll {
    /// Cost of each frame: the draw's start to the end of its present, in microseconds.
    cost_us: Vec<f32>,
    /// Time between two presents, in microseconds.
    interval_us: Vec<f32>,
    last_present: Option<Instant>,
    present_failures: u64,
    rows_per_frame: f32,
    dir: f32,
    /// The scroll range: from the first file row (folders sort first) to the end, so the
    /// frames draw ordinary file rows, not the block of folders at the top.
    lo_px: f32,
    start_row: usize,
    folder_rows: u64,
    file_rows: u64,
    end: Instant,
}

impl Scroll {
    fn attempted_frames(&self) -> u64 {
        self.cost_us.len() as u64 + self.present_failures
    }
}

struct Lean {
    pal: Palette,
    dir: PathBuf,
    label: String,
    expect: Option<usize>,
    process_start: Instant,
    age_known: bool,
    marks: Marks,
    frames: Frames,
    read: Option<FolderRead>,
    read_started: Option<Instant>,
    /// Set on the worker thread, by the read's wake, when the read has finished.
    read_finished: Arc<OnceLock<Instant>>,
    list: Listing,
    /// Entries the read gave, before any check: `entries` stays 0 when the count is rejected.
    read_entries: Option<usize>,
    folders: usize,
    scroll_px: f32,
    mem_secs: u64,
    scroll_secs: u64,
    timeout_secs: u64,
    mem: Option<Mem>,
    mem_list: Option<Mem>,
    peak: Option<String>,
    scroll: Option<Scroll>,
    draw: Option<Draw>,
    present_failures: u64,
    status: Option<Status>,
}

impl Lean {
    /// Milliseconds since the process was created.
    fn ms(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.process_start).as_secs_f64() * 1000.0
    }

    fn max_scroll(&self, view_h: f32) -> f32 {
        (self.list.len() as f32 * ROW_H - view_h).max(0.0)
    }

    fn scroll_by(&mut self, cx: &Cx<'_, Msg>, px: f32) {
        let view_h = cx.size().1 - HEAD_H;
        self.scroll_px = (self.scroll_px + px).clamp(0.0, self.max_scroll(view_h));
    }

    fn done(&self) -> bool {
        self.status.is_some()
    }

    /// The stage the run is waiting for, named in a timeout.
    fn stage(&self) -> &'static str {
        if self.marks.first_present.is_none() {
            "first_present"
        } else if self.marks.list_ready.is_none() {
            "listing"
        } else if self.marks.list_present.is_none() {
            "list_present"
        } else if self.mem.is_none() || self.mem_list.is_none() {
            "memory_sample"
        } else {
            "scroll"
        }
    }

    /// Starts the folder read on a worker. Called after the first frame is on screen.
    fn start_read(&mut self, cx: &mut Cx<'_, Msg>) {
        let proxy = cx.proxy();
        let finished = Arc::clone(&self.read_finished);
        let now = Instant::now();
        self.read_started = Some(now);
        self.marks.read_start = Some(self.ms(now));
        match FolderRead::start(self.dir.clone(), move || {
            let _ = finished.set(Instant::now());
            proxy.send(Msg::Listed);
        }) {
            Ok(r) => self.read = Some(r),
            Err(e) => self.finish(cx, Status::ReadError(format!("cannot start the read: {e}"))),
        }
    }

    /// Starts the scroll (or ends the run) once the list is shown and both memory samples are in.
    fn advance(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.done()
            || self.scroll.is_some()
            || self.marks.list_present.is_none()
            || self.mem.is_none()
            || self.mem_list.is_none()
        {
            return;
        }
        if self.scroll_secs == 0 {
            self.finish(cx, Status::Ok);
            return;
        }
        let start_row = (0..self.list.len())
            .find(|&r| self.list.entry(r).is_some_and(|e| e.kind != Kind::Folder))
            .unwrap_or(0);
        let view_h = cx.size().1 - HEAD_H;
        let lo_px = (start_row as f32 * ROW_H).min(self.max_scroll(view_h));
        self.scroll_px = lo_px;
        self.scroll = Some(Scroll {
            cost_us: Vec::with_capacity(20_000),
            interval_us: Vec::with_capacity(20_000),
            last_present: None,
            present_failures: 0,
            rows_per_frame: 3.0,
            dir: 1.0,
            lo_px,
            start_row,
            folder_rows: 0,
            file_rows: 0,
            end: cx.now() + Duration::from_secs(self.scroll_secs),
        });
        cx.request_redraw_all();
    }

    fn finish(&mut self, cx: &mut Cx<'_, Msg>, status: Status) {
        if self.done() {
            return;
        }
        self.peak = sys::peak();
        let status = if matches!(status, Status::Ok) && self.peak.is_none() {
            Status::MemoryError("peak")
        } else {
            status
        };
        EXIT.store(status.code(), Ordering::SeqCst);
        if let Some(d) = status.detail() {
            eprintln!("s8-lean: {}: {d}", status.name());
        }
        self.status = Some(status);
        println!("{}", self.json());
        cx.exit();
    }

    fn json(&self) -> String {
        let f = |v: Option<f64>| v.map_or("null".to_string(), |v| format!("{v:.1}"));
        let u = |v: Option<u64>| v.map_or("null".to_string(), |v| v.to_string());
        let m = &self.marks;
        let fr = &self.frames;
        let status = self.status.as_ref();
        let mut s = String::from("{\"spike\":\"s8-lean\"");
        s += &format!(",\"status\":\"{}\"", status.map_or("running", Status::name));
        match status.and_then(Status::detail) {
            Some(d) => s += &format!(",\"error\":{d:?}"),
            None => s += ",\"error\":null",
        }
        s += &format!(",\"os\":\"{}\"", std::env::consts::OS);
        s += &format!(",\"label\":{:?}", self.label);
        s += &format!(",\"dir\":{:?}", self.dir.display().to_string());
        s += &format!(",\"expect\":{}", u(self.expect.map(|n| n as u64)));
        s += &format!(",\"read_entries\":{}", u(self.read_entries.map(|n| n as u64)));
        s += &format!(",\"entries\":{}", self.list.all().len());
        s += &format!(",\"rows\":{}", self.list.len());
        s += &format!(",\"folders\":{}", self.folders);
        s += &format!(",\"start_known\":{}", self.age_known);
        s += &format!(",\"exe_bytes\":{}", sys::exe_bytes());
        s += &format!(
            ",\"marks_ms\":{{\"main\":{:.1},\"window\":{},\"first_draw\":{},\"first_present\":{},\"first_present_any\":{},\"read_start\":{},\"read_done\":{},\"list_ready\":{},\"list_present\":{}}}",
            m.main,
            f(m.window),
            f(m.first_draw),
            f(m.first_present),
            f(m.first_present_any),
            f(m.read_start),
            f(m.read_done),
            f(m.list_ready),
            f(m.list_present)
        );
        // Keep the 60 Hz time comparison as a diagnostic. PLAN §1 judges by frame index.
        let gap = match (m.first_present, m.list_present) {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        };
        s += &format!(
            ",\"list_after_first_ms\":{},\"list_within_refresh\":{}",
            f(gap),
            gap.map_or("null".to_string(), |g| (g <= 1000.0 / 60.0).to_string())
        );
        let after = match (fr.first_present, fr.list_present) {
            (Some(a), Some(b)) => b.checked_sub(a),
            _ => None,
        };
        s += &format!(
            ",\"frames\":{{\"first_present\":{},\"list_requested\":{},\"list_present\":{},\"list_frames_after_first\":{},\"list_in_first_two_frames\":{}}}",
            u(fr.first_present),
            u(fr.list_requested),
            u(fr.list_present),
            u(after),
            after.map_or("null".to_string(), |n| (n <= 1).to_string())
        );
        s += &format!(
            ",\"list_ms\":{{\"read\":{},\"deliver\":{},\"set_entries\":{}}}",
            f(m.read_ms),
            f(m.deliver_ms),
            f(m.set_entries_ms)
        );
        let mem = |name: &str, mem: &Option<Mem>| match mem {
            Some(mem) => {
                let mut s = format!(",\"{name}\":{{\"at_ms\":{:.1}", mem.at_ms);
                if let Some(timing) = mem.timing {
                    s += &format!(",\"timing\":\"{timing}\"");
                }
                for (k, v) in &mem.values {
                    s += &format!(",\"{k}\":{v}");
                }
                s + "}"
            }
            None => format!(",\"{name}\":null"),
        };
        s += &mem("mem", &self.mem);
        s += &mem("mem_after_list", &self.mem_list);
        match &self.peak {
            Some(peak) => s += &format!(",\"peak\":{{{peak}}}"),
            None => s += ",\"peak\":null",
        }
        s += &format!(
            ",\"present_failures\":{},\"scroll_present_failures\":{},\"scroll_attempted_frames\":{}",
            self.present_failures,
            self.scroll.as_ref().map_or(0, |sc| sc.present_failures),
            self.scroll.as_ref().map_or(0, Scroll::attempted_frames)
        );
        match &self.scroll {
            Some(sc) if !sc.cost_us.is_empty() => {
                let mut c = sc.cost_us.clone();
                let mut i = sc.interval_us.clone();
                c.sort_by(|a, b| a.total_cmp(b));
                i.sort_by(|a, b| a.total_cmp(b));
                let q = |v: &[f32], p: f64| -> f64 {
                    if v.is_empty() {
                        return 0.0;
                    }
                    let k = ((v.len() as f64 * p).ceil() as usize).clamp(1, v.len()) - 1;
                    v[k] as f64 / 1000.0
                };
                let le8_count = c.iter().filter(|&&x| x <= 8000.0).count();
                let le8 = le8_count as f64 / sc.attempted_frames() as f64;
                let mean = c.iter().map(|&x| x as f64).sum::<f64>() / c.len() as f64 / 1000.0;
                let drawn = (sc.folder_rows + sc.file_rows).max(1) as f64;
                s += &format!(
                    ",\"scroll\":{{\"frames\":{},\"frames_le_8ms\":{},\"secs\":{},\"rows_per_frame\":{},\"start_row\":{},\"file_row_share\":{:.4},\"cost_ms\":{{\"mean\":{:.3},\"p50\":{:.3},\"p95\":{:.3},\"p99\":{:.3},\"max\":{:.3}}},\"interval_ms\":{{\"p50\":{:.3},\"p95\":{:.3},\"max\":{:.3}}},\"frac_cost_le_8ms\":{:.6}}}",
                    c.len(),
                    le8_count,
                    self.scroll_secs,
                    sc.rows_per_frame,
                    sc.start_row,
                    sc.file_rows as f64 / drawn,
                    mean,
                    q(&c, 0.5),
                    q(&c, 0.95),
                    q(&c, 0.99),
                    q(&c, 1.0),
                    q(&i, 0.5),
                    q(&i, 0.95),
                    q(&i, 1.0),
                    le8
                );
            }
            _ => s += ",\"scroll\":null",
        }
        s += "}";
        s
    }
}

impl App for Lean {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        self.marks.window = Some(self.ms(cx.now()));
        if !self.age_known {
            self.finish(cx, Status::ClockError);
            return;
        }
        // Nothing is read before the first frame (PLAN section 1): the read starts in
        // `presented`, once the first frame is on screen.
        cx.timer_at("mem", self.process_start + Duration::from_secs(self.mem_secs));
        cx.timer_at("timeout", self.process_start + Duration::from_secs(self.timeout_secs));
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        match event {
            Event::Wheel { dy, precise, .. } => {
                // The same function the script uses.
                let px = if precise { -dy } else { -dy * 3.0 * ROW_H };
                self.scroll_by(cx, px);
                cx.request_redraw_all();
            }
            Event::Resize { .. } | Event::Scale(_) => cx.request_redraw_all(),
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.request_redraw_all();
            }
            Event::Focus(_) => cx.request_redraw_all(),
            Event::CloseRequested => self.finish(cx, Status::Closed),
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        let Msg::Listed = message;
        let Some(read) = self.read.as_mut() else {
            return;
        };
        let Some((dir, result)) = read.take_checked() else {
            return;
        };
        let now = Instant::now();
        let finished = self.read_finished.get().copied();
        if let (Some(s), Some(f)) = (self.read_started, finished) {
            self.marks.read_ms = Some(f.duration_since(s).as_secs_f64() * 1000.0);
            self.marks.deliver_ms = Some(now.duration_since(f).as_secs_f64() * 1000.0);
            self.marks.read_done = Some(self.ms(f));
        }
        let entries = match result {
            Ok(entries) => entries,
            Err(e) => {
                self.finish(cx, Status::ReadError(format!("{}: {e}", dir.display())));
                return;
            }
        };
        self.read_entries = Some(entries.len());
        if let Some(want) = self.expect {
            if entries.len() != want {
                self.finish(cx, Status::CountMismatch { got: entries.len(), want });
                return;
            }
        }
        self.folders = entries.iter().filter(|e| e.kind == Kind::Folder).count();
        self.list.set_folder(Some(dir));
        // Hidden entries are already shown (set in `main`), so this is the only rebuild.
        let t = Instant::now();
        self.list.set_entries(entries);
        self.marks.set_entries_ms = Some(t.elapsed().as_secs_f64() * 1000.0);
        self.marks.list_ready = Some(self.ms(Instant::now()));
        self.frames.list_requested = Some(cx.next_frame());
        cx.request_redraw_all();
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if self.done() {
            return;
        }
        let target = match name {
            "mem" => &mut self.mem,
            "mem_list" => &mut self.mem_list,
            "timeout" => {
                self.finish(cx, Status::Timeout(self.stage()));
                return;
            }
            _ => return,
        };
        let sampled_at = Instant::now();
        let Some(values) = sys::memory() else {
            let sample = if name == "mem" { "at rest" } else { "after list" };
            self.finish(cx, Status::MemoryError(sample));
            return;
        };
        let at_ms = sampled_at.saturating_duration_since(self.process_start).as_secs_f64() * 1000.0;
        let timing = (name == "mem").then(|| {
            let delta = at_ms - self.mem_secs as f64 * 1000.0;
            if delta > MEMORY_TOLERANCE_MS {
                "late"
            } else if delta < -MEMORY_TOLERANCE_MS {
                "early"
            } else {
                "on_time"
            }
        });
        *target = Some(Mem { at_ms, timing, values });
        self.advance(cx);
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        let now = report.at;
        let at = self.ms(now);
        if report.attempted && !report.ok {
            self.present_failures += 1;
        }
        if report.ok && self.marks.first_present_any.is_none() {
            self.marks.first_present_any = Some(at);
        }
        if report.ok && report.on_screen {
            if self.marks.first_present.is_none() {
                self.marks.first_present = Some(at);
                self.frames.first_present = Some(report.frame);
                self.start_read(cx);
            }
            if let Some(lf) = self.frames.list_requested {
                if report.frame >= lf && self.marks.list_present.is_none() {
                    self.marks.list_present = Some(at);
                    self.frames.list_present = Some(report.frame);
                    cx.timer_at("mem_list", now + MEM_AFTER_LIST);
                }
            }
        }
        if self.done() {
            return;
        }
        let drawn = self.draw.take();
        // The script: next frame, uncapped, so the numbers are the cost of a frame and not the
        // display's rate.
        if let Some(sc) = self.scroll.as_mut() {
            if report.attempted && !report.repeat {
                if let Some(draw) = drawn.filter(|_| report.ok && report.on_screen) {
                    sc.cost_us.push(now.duration_since(draw.started).as_secs_f32() * 1e6);
                    if let Some(last) = sc.last_present {
                        sc.interval_us.push(now.duration_since(last).as_secs_f32() * 1e6);
                    }
                    sc.last_present = Some(now);
                    sc.folder_rows += draw.folder_rows;
                    sc.file_rows += draw.file_rows;
                } else {
                    sc.present_failures += 1;
                }
            }
            if now >= sc.end {
                let status = if sc.cost_us.is_empty() {
                    Status::PresentError("scroll produced no successful visible presents")
                } else if sc.present_failures * 100 > sc.attempted_frames() * MAX_SCROLL_MISS_PERCENT {
                    Status::PresentError("more than 1% of attempted scroll frames missed presentation")
                } else {
                    Status::Ok
                };
                self.finish(cx, status);
                return;
            }
            let view_h = cx.size().1 - HEAD_H;
            let max = (self.list.len() as f32 * ROW_H - view_h).max(0.0);
            let lo = sc.lo_px.min(max);
            let step = sc.rows_per_frame * ROW_H * sc.dir;
            let next = self.scroll_px + step;
            if next <= lo || next >= max {
                sc.dir = -sc.dir;
            }
            self.scroll_px = next.clamp(lo, max);
            cx.request_redraw_all();
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        let t = Instant::now();
        if self.marks.first_draw.is_none() {
            self.marks.first_draw = Some(self.ms(t));
        }
        let pal = self.pal;
        let (w, h) = cx.size();
        p.fill(damage, pal.page);

        let head = Rect::new(0.0, 0.0, w, HEAD_H);
        p.fill(head, pal.title);
        let title = format!(
            "{}   {} entries",
            self.list.folder().map_or(String::new(), |f| f.display().to_string()),
            self.list.len()
        );
        p.text(Face::Semibold, 13.0, 12.0, head.cy(), &title, pal.text, w - 24.0);

        let first = (self.scroll_px / ROW_H).floor() as usize;
        let mut y = HEAD_H - (self.scroll_px - first as f32 * ROW_H);
        let mut row = first;
        let (mut folders, mut files) = (0u64, 0u64);
        while y < h {
            let Some(e) = self.list.entry(row) else { break };
            let r = Rect::new(0.0, y, w, ROW_H);
            if row % 2 == 1 {
                p.fill_a(r, pal.hover, 0.4);
            }
            if e.kind == Kind::Folder {
                folders += 1;
            } else {
                files += 1;
            }
            row_text(p, &pal, e, y + ROW_H / 2.0, w);
            y += ROW_H;
            row += 1;
        }
        self.draw = Some(Draw { started: t, folder_rows: folders, file_rows: files });
    }
}

fn row_text(p: &mut Painter, pal: &Palette, e: &Entry, cy: f32, w: f32) {
    let ink = if e.kind == Kind::Folder { pal.folder } else { pal.text };
    p.text(Face::Ui, 13.0, 12.0, cy, &e.name, ink, (w - 260.0).max(100.0));
    let kind = match e.kind {
        Kind::Folder => "Folder",
        Kind::File => "File",
        Kind::Other => "Other",
    };
    p.text(Face::Ui, 13.0, w - 230.0, cy, kind, pal.muted, 80.0);
    p.text(Face::Ui, 13.0, w - 130.0, cy, &format!("{} B", e.size), pal.muted, 110.0);
}

const USAGE: &str = "usage: s8-lean --dir PATH [--expect N] [--label TEXT] [--scroll-secs N] [--mem-secs N] [--timeout-secs N] [--no-scroll]";

fn main() {
    let entered = Instant::now();
    let start = sys::process_start();
    let process_start = start.unwrap_or(entered);
    let mut dir = None;
    let mut label = String::new();
    let mut expect = None;
    let mut scroll_secs = 3u64;
    let mut mem_secs = 3u64;
    let mut timeout_secs = 60u64;
    let mut args = std::env::args().skip(1);
    let num = |v: Option<String>, flag: &str| -> u64 {
        match v.as_deref().map(str::parse::<u64>) {
            Some(Ok(n)) => n,
            _ => {
                eprintln!("s8-lean: {flag} needs a whole number\n{USAGE}");
                std::process::exit(2);
            }
        }
    };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--dir" => dir = args.next().map(PathBuf::from),
            "--label" => label = args.next().unwrap_or_default(),
            "--expect" => expect = Some(num(args.next(), "--expect") as usize),
            "--scroll-secs" => scroll_secs = num(args.next(), "--scroll-secs"),
            "--mem-secs" => mem_secs = num(args.next(), "--mem-secs"),
            "--timeout-secs" => timeout_secs = num(args.next(), "--timeout-secs"),
            "--no-scroll" => scroll_secs = 0,
            other => {
                eprintln!("s8-lean: unknown argument {other:?}\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let Some(dir) = dir else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let dark = mdshared_ui::platform::system_is_dark();
    let mut list = Listing::new();
    // Every entry counts, the hidden ones too. Set before any entry arrives, so `set_entries`
    // is the only time the rows are built.
    list.set_show_hidden(true);
    let app = Lean {
        pal: if dark { DARK } else { LIGHT },
        dir,
        label,
        expect,
        process_start,
        age_known: start.is_some(),
        marks: Marks {
            main: entered.saturating_duration_since(process_start).as_secs_f64() * 1000.0,
            ..Marks::default()
        },
        frames: Frames::default(),
        read: None,
        read_started: None,
        read_finished: Arc::new(OnceLock::new()),
        list,
        read_entries: None,
        folders: 0,
        scroll_px: 0.0,
        mem_secs,
        scroll_secs,
        timeout_secs,
        mem: None,
        mem_list: None,
        peak: None,
        scroll: None,
        draw: None,
        present_failures: 0,
        status: None,
    };
    let config = Config::new("mdfile S8")
        .size(900.0, 600.0)
        .min_size(420.0, 260.0)
        .app_id("mdfile-s8-lean")
        .dark(dark);
    if let Err(e) = host::run(config, app) {
        eprintln!("s8-lean: {e}");
        std::process::exit(1);
    }
    std::process::exit(EXIT.load(Ordering::SeqCst));
}

/// Process age and memory, per platform.
mod sys {
    use std::time::Instant;
    #[cfg(any(target_os = "linux", windows))]
    use std::time::Duration;

    pub fn exe_bytes() -> u64 {
        std::env::current_exe()
            .and_then(std::fs::metadata)
            .map_or(0, |m| m.len())
    }

    /// Pair a wall/boot clock reading with Instant. Discard attempts interrupted by scheduling.
    #[cfg(any(target_os = "linux", windows))]
    fn align_process_start(mut age_now: impl FnMut() -> Option<Duration>) -> Option<Instant> {
        for _ in 0..5 {
            let before = Instant::now();
            let age = age_now()?;
            let span = before.elapsed();
            if span <= Duration::from_millis(1) {
                return (before + span / 2).checked_sub(age);
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    pub fn process_start() -> Option<Instant> {
        // starttime (field 22 of /proc/self/stat) is in clock ticks since boot: 10 ms steps.
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let (_, rest) = stat.rsplit_once(')')?;
        let ticks = rest.split_whitespace().nth(19)?.parse::<f64>().ok()?;
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        if hz <= 0.0 {
            return None;
        }
        align_process_start(|| {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let ok = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } == 0;
            let now = ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9;
            ok.then(|| Duration::from_secs_f64((now - ticks / hz).max(0.0)))
        })
    }

    #[cfg(target_os = "linux")]
    fn status_kb(key: &str) -> Option<u64> {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        s.lines()
            .find(|l| l.starts_with(key))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    /// RSS and the private part of it (smaps_rollup's Private_Clean + Private_Dirty), in KiB.
    #[cfg(target_os = "linux")]
    pub fn memory() -> Option<Vec<(&'static str, u64)>> {
        let s = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
        let get = |key: &str| {
            s.lines()
                .find(|l| l.starts_with(key))?
                .split_whitespace()
                .nth(1)?
                .parse::<u64>()
                .ok()
        };
        Some(vec![
            ("rss_kb", status_kb("VmRSS:")?),
            ("private_kb", get("Private_Clean:")? + get("Private_Dirty:")?),
            ("vm_size_kb", status_kb("VmSize:")?),
        ])
    }

    #[cfg(target_os = "linux")]
    pub fn peak() -> Option<String> {
        Some(format!("\"rss_kb\":{}", status_kb("VmHWM:")?))
    }

    #[cfg(windows)]
    pub fn process_start() -> Option<Instant> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        if ok == 0 {
            return None;
        }
        let q = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        let created = q(c);
        align_process_start(|| {
            let mut now = zero;
            unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
            let elapsed = q(now).checked_sub(created)?;
            // FILETIME uses 100 ns units.
            Some(Duration::from_nanos(elapsed.checked_mul(100)?))
        })
    }

    #[cfg(windows)]
    fn counters() -> Option<windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX> {
        use windows_sys::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                c.cb,
            )
        };
        (ok != 0).then_some(c)
    }

    /// Private bytes (what Task Manager calls "Memory (private working set)" is smaller;
    /// `PrivateUsage` is the commit charge, mdview's "private") and the working set, in bytes.
    #[cfg(windows)]
    pub fn memory() -> Option<Vec<(&'static str, u64)>> {
        let c = counters()?;
        Some(vec![
            ("private_bytes", c.PrivateUsage as u64),
            ("working_set_bytes", c.WorkingSetSize as u64),
        ])
    }

    #[cfg(windows)]
    pub fn peak() -> Option<String> {
        let c = counters()?;
        Some(format!(
            "\"working_set_bytes\":{},\"private_bytes\":{}",
            c.PeakWorkingSetSize as u64, c.PeakPagefileUsage as u64
        ))
    }

    // Only Windows and Linux have the counters this benchmark requires.
    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn process_start() -> Option<Instant> {
        None
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn memory() -> Option<Vec<(&'static str, u64)>> {
        None
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn peak() -> Option<String> {
        None
    }
}
