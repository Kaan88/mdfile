//! Spike S8, the lean baseline: `app_skeleton` (toolkit commit 745a073) with a folder listed by
//! `dirlist` in a plain rows view. Throwaway code.
//!
//! Marks (ms since the process was created, see `sys::process_age_ms`):
//! `main`, `window` (App::start: window exists, hidden), `first_draw`, `first_present` (first
//! frame the host reports ok and on screen), `list_ready` (the folder's entries arrived and went
//! into the Listing), `list_present` (first frame shown after that). Then a memory sample at
//! 3 s after `main`, a scripted scroll that records the cost of every frame, and one line of
//! JSON on stdout when the run ends.
//!
//! `s8-lean --dir PATH [--label TEXT] [--scroll-secs N] [--mem-secs N] [--no-scroll]`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mdshared_app::dirlist::{Entry, FolderRead, Kind, Listing};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{self, App, Config, Cx, Event, Presented};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

const ROW_H: f32 = 22.0;
const HEAD_H: f32 = 36.0;

enum Msg {
    Listed,
}

#[derive(Default)]
struct Marks {
    main: f64,
    window: Option<f64>,
    first_draw: Option<f64>,
    first_present: Option<f64>,
    first_present_any: Option<f64>,
    list_ready: Option<f64>,
    list_present: Option<f64>,
    read_ms: Option<f64>,
    set_entries_ms: Option<f64>,
}

struct Mem {
    at_ms: f64,
    values: Vec<(&'static str, u64)>,
}

struct Scroll {
    /// Cost of each frame: the draw's start to the end of its present, in microseconds.
    cost_us: Vec<f32>,
    /// Time between two presents, in microseconds.
    interval_us: Vec<f32>,
    last_present: Option<Instant>,
    rows_per_frame: f32,
    dir: f32,
    end: Instant,
}

struct Lean {
    pal: Palette,
    dir: PathBuf,
    label: String,
    t0: Instant,
    /// Milliseconds the process had lived when `main` ran (0 when unknown).
    age_at_main: f64,
    age_known: bool,
    marks: Marks,
    read: Option<FolderRead>,
    read_started: Option<Instant>,
    list: Listing,
    list_frame: Option<u64>,
    scroll_px: f32,
    mem_secs: u64,
    scroll_secs: u64,
    mem: Option<Mem>,
    scroll: Option<Scroll>,
    scrolled: bool,
    draw_started: Option<Instant>,
    done: bool,
}

impl Lean {
    /// Milliseconds since the process was created.
    fn ms(&self, at: Instant) -> f64 {
        self.age_at_main + at.duration_since(self.t0).as_secs_f64() * 1000.0
    }

    fn max_scroll(&self, view_h: f32) -> f32 {
        (self.list.len() as f32 * ROW_H - view_h).max(0.0)
    }

    fn scroll_by(&mut self, cx: &Cx<'_, Msg>, px: f32) {
        let view_h = cx.size().1 - HEAD_H;
        self.scroll_px = (self.scroll_px + px).clamp(0.0, self.max_scroll(view_h));
    }

    fn begin_scroll(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = cx.now();
        self.scroll = Some(Scroll {
            cost_us: Vec::with_capacity(20_000),
            interval_us: Vec::with_capacity(20_000),
            last_present: None,
            rows_per_frame: 3.0,
            dir: 1.0,
            end: now + Duration::from_secs(self.scroll_secs),
        });
        self.scrolled = true;
        cx.request_redraw_all();
    }

    fn finish(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.done {
            return;
        }
        self.done = true;
        println!("{}", self.json());
        cx.exit();
    }

    fn json(&self) -> String {
        let f = |v: Option<f64>| v.map_or("null".to_string(), |v| format!("{v:.1}"));
        let m = &self.marks;
        let mut s = String::from("{\"spike\":\"s8-lean\"");
        s += &format!(",\"os\":\"{}\"", std::env::consts::OS);
        s += &format!(",\"label\":{:?}", self.label);
        s += &format!(",\"dir\":{:?}", self.dir.display().to_string());
        s += &format!(",\"entries\":{}", self.list.len());
        s += &format!(",\"start_known\":{}", self.age_known);
        s += &format!(",\"exe_bytes\":{}", sys::exe_bytes());
        s += &format!(
            ",\"marks_ms\":{{\"main\":{:.1},\"window\":{},\"first_draw\":{},\"first_present\":{},\"first_present_any\":{},\"list_ready\":{},\"list_present\":{}}}",
            m.main,
            f(m.window),
            f(m.first_draw),
            f(m.first_present),
            f(m.first_present_any),
            f(m.list_ready),
            f(m.list_present)
        );
        s += &format!(
            ",\"list_ms\":{{\"read\":{},\"set_entries\":{}}}",
            f(m.read_ms),
            f(m.set_entries_ms)
        );
        match &self.mem {
            Some(mem) => {
                s += &format!(",\"mem\":{{\"at_ms\":{:.1}", mem.at_ms);
                for (k, v) in &mem.values {
                    s += &format!(",\"{k}\":{v}");
                }
                s += "}";
            }
            None => s += ",\"mem\":null",
        }
        s += &format!(",\"peak\":{{{}}}", sys::peak());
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
                let le8 = c.iter().filter(|&&x| x <= 8000.0).count() as f64 / c.len() as f64;
                let mean = c.iter().map(|&x| x as f64).sum::<f64>() / c.len() as f64 / 1000.0;
                s += &format!(
                    ",\"scroll\":{{\"frames\":{},\"secs\":{},\"rows_per_frame\":{},\"cost_ms\":{{\"mean\":{:.3},\"p50\":{:.3},\"p95\":{:.3},\"p99\":{:.3},\"max\":{:.3}}},\"interval_ms\":{{\"p50\":{:.3},\"p95\":{:.3},\"max\":{:.3}}},\"frac_cost_le_8ms\":{:.4}}}",
                    c.len(),
                    self.scroll_secs,
                    sc.rows_per_frame,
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
        // The read runs on a worker; its wake only sends a message.
        let proxy = cx.proxy();
        self.read_started = Some(Instant::now());
        match FolderRead::start(self.dir.clone(), move || {
            proxy.send(Msg::Listed);
        }) {
            Ok(r) => self.read = Some(r),
            Err(e) => eprintln!("s8-lean: cannot start the read: {e}"),
        }
        cx.timer_at("mem", self.t0 + Duration::from_secs(self.mem_secs));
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
            Event::CloseRequested => self.finish(cx),
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        let Msg::Listed = message;
        let Some(read) = self.read.as_mut() else {
            return;
        };
        let Some((dir, entries)) = read.take() else {
            return;
        };
        let now = Instant::now();
        if let Some(s) = self.read_started {
            self.marks.read_ms = Some(now.duration_since(s).as_secs_f64() * 1000.0);
        }
        self.list.set_folder(Some(dir));
        let t = Instant::now();
        self.list.set_entries(entries);
        // Count every entry, the hidden ones too, so the list is as long as the folder.
        self.list.set_show_hidden(true);
        self.marks.set_entries_ms = Some(t.elapsed().as_secs_f64() * 1000.0);
        self.marks.list_ready = Some(self.ms(Instant::now()));
        self.list_frame = Some(cx.next_frame());
        cx.request_redraw_all();
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name != "mem" {
            return;
        }
        self.mem = Some(Mem {
            at_ms: self.ms(cx.now()),
            values: sys::memory(),
        });
        if self.scroll_secs == 0 {
            self.finish(cx);
        } else if self.list_frame.is_none() {
            // The listing never arrived: nothing to scroll.
            self.finish(cx);
        } else {
            self.begin_scroll(cx);
        }
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        let now = Instant::now();
        let at = self.ms(now);
        if report.ok && self.marks.first_present_any.is_none() {
            self.marks.first_present_any = Some(at);
        }
        if report.ok && report.on_screen {
            if self.marks.first_present.is_none() {
                self.marks.first_present = Some(at);
            }
            if let Some(lf) = self.list_frame {
                if report.frame >= lf && self.marks.list_present.is_none() {
                    self.marks.list_present = Some(at);
                }
            }
        }
        if let Some(started) = self.draw_started.take() {
            if let Some(sc) = self.scroll.as_mut() {
                if !self.done {
                    sc.cost_us.push(now.duration_since(started).as_secs_f32() * 1e6);
                    if let Some(last) = sc.last_present {
                        sc.interval_us.push(now.duration_since(last).as_secs_f32() * 1e6);
                    }
                    sc.last_present = Some(now);
                }
            }
        }
        // The script: next frame, uncapped, so the numbers are the cost of a frame and not the
        // display's rate.
        if let Some(sc) = self.scroll.as_mut() {
            if now >= sc.end {
                self.finish(cx);
                return;
            }
            let view_h = cx.size().1 - HEAD_H;
            let max = (self.list.len() as f32 * ROW_H - view_h).max(0.0);
            let step = sc.rows_per_frame * ROW_H * sc.dir;
            let next = self.scroll_px + step;
            if next <= 0.0 || next >= max {
                sc.dir = -sc.dir;
            }
            self.scroll_px = next.clamp(0.0, max);
            cx.request_redraw_all();
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        let t = Instant::now();
        self.draw_started = Some(t);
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
        while y < h {
            let Some(e) = self.list.entry(row) else { break };
            let r = Rect::new(0.0, y, w, ROW_H);
            if row % 2 == 1 {
                p.fill_a(r, pal.hover, 0.4);
            }
            row_text(p, &pal, e, y + ROW_H / 2.0, w);
            y += ROW_H;
            row += 1;
        }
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

fn main() {
    let t0 = Instant::now();
    let (age, known) = sys::process_age_ms();
    let mut dir = None;
    let mut label = String::new();
    let mut scroll_secs = 3u64;
    let mut mem_secs = 3u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--dir" => dir = args.next().map(PathBuf::from),
            "--label" => label = args.next().unwrap_or_default(),
            "--scroll-secs" => scroll_secs = args.next().and_then(|s| s.parse().ok()).unwrap_or(3),
            "--mem-secs" => mem_secs = args.next().and_then(|s| s.parse().ok()).unwrap_or(3),
            "--no-scroll" => scroll_secs = 0,
            _ => {}
        }
    }
    let Some(dir) = dir else {
        eprintln!("usage: s8-lean --dir PATH [--label TEXT] [--scroll-secs N] [--mem-secs N] [--no-scroll]");
        std::process::exit(2);
    };
    let dark = mdshared_ui::platform::system_is_dark();
    let app = Lean {
        pal: if dark { DARK } else { LIGHT },
        dir,
        label,
        t0,
        age_at_main: age,
        age_known: known,
        marks: Marks {
            main: age,
            ..Marks::default()
        },
        read: None,
        read_started: None,
        list: Listing::new(),
        list_frame: None,
        scroll_px: 0.0,
        mem_secs,
        scroll_secs,
        mem: None,
        scroll: None,
        scrolled: false,
        draw_started: None,
        done: false,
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
}

/// Process age and memory, per platform.
mod sys {
    pub fn exe_bytes() -> u64 {
        std::env::current_exe()
            .and_then(std::fs::metadata)
            .map_or(0, |m| m.len())
    }

    #[cfg(target_os = "linux")]
    pub fn process_age_ms() -> (f64, bool) {
        // starttime (field 22 of /proc/self/stat) is in clock ticks since boot: 10 ms steps.
        let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
            return (0.0, false);
        };
        let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
            return (0.0, false);
        };
        let Some(ticks) = rest.split_whitespace().nth(19).and_then(|v| v.parse::<f64>().ok())
        else {
            return (0.0, false);
        };
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        let now = ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9;
        (((now - ticks / hz) * 1000.0).max(0.0), true)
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
    pub fn memory() -> Vec<(&'static str, u64)> {
        let mut v = vec![("rss_kb", status_kb("VmRSS:").unwrap_or(0))];
        if let Ok(s) = std::fs::read_to_string("/proc/self/smaps_rollup") {
            let get = |k: &str| {
                s.lines()
                    .find(|l| l.starts_with(k))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|x| x.parse::<u64>().ok())
                    .unwrap_or(0)
            };
            v.push(("private_kb", get("Private_Clean:") + get("Private_Dirty:")));
        }
        v.push(("vm_size_kb", status_kb("VmSize:").unwrap_or(0)));
        v
    }

    #[cfg(target_os = "linux")]
    pub fn peak() -> String {
        format!("\"rss_kb\":{}", status_kb("VmHWM:").unwrap_or(0))
    }

    // ---- Windows. Not compiled in the Linux dry run. ----

    #[cfg(windows)]
    pub fn process_age_ms() -> (f64, bool) {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u, mut now) = (zero, zero, zero, zero, zero);
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
        let q = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        if ok == 0 || q(now) < q(c) {
            return (0.0, false);
        }
        // 100 ns units.
        ((q(now) - q(c)) as f64 / 10_000.0, true)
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
    pub fn memory() -> Vec<(&'static str, u64)> {
        match counters() {
            Some(c) => vec![
                ("private_bytes", c.PrivateUsage as u64),
                ("working_set_bytes", c.WorkingSetSize as u64),
            ],
            None => vec![],
        }
    }

    #[cfg(windows)]
    pub fn peak() -> String {
        match counters() {
            Some(c) => format!(
                "\"working_set_bytes\":{},\"private_bytes\":{}",
                c.PeakWorkingSetSize as u64, c.PeakPagefileUsage as u64
            ),
            None => String::new(),
        }
    }

    // Anything else (macOS): no numbers, the run still works.
    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn process_age_ms() -> (f64, bool) {
        (0.0, false)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn memory() -> Vec<(&'static str, u64)> {
        vec![]
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn peak() -> String {
        String::new()
    }
}
