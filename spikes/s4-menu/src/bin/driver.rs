//! The S4 driver: starts the helper, sends it requests over its stdin/stdout, applies the
//! deadlines, kills a stalled helper, and prints the trees, the per-type table and the timings.
//! Runs anywhere against `fakehelper`; against the real `helper` on Windows.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use s4_menu::fixture::{self, CheckedFile, Fixture};
use s4_menu::protocol::{Request, Response};
use s4_menu::report::{self, Row};
use s4_menu::session::{ms, Helper, Outcome};
use s4_menu::tree::{self, Menu};
use s4_menu::watch::Policy;

const USAGE: &str = "\
usage: driver [--helper EXE] COMMAND [options] PATH...

commands:
  tree PATH...    build each path's menu, walk it, fill its submenus, print the tree and the table
      --list FILE       read the paths from FILE (one per line; # starts a comment)
      --runs N          warm builds per path after the first (default 5)
      --one-helper      one helper for all paths (default: a fresh helper per path, so every
                        path has a cold time)
      --together        all paths as ONE selection (they must share a folder)
      --no-expand       do not fill submenus
      --depth N         fill submenus this deep (default 3)
      --no-icons        do not read icon pixels
      --extended        ask for the extended verbs (as Shift+right-click)
      --cmf HEX         QueryContextMenu flags, e.g. 0x90 (overrides --extended)
      --json FILE       write every tree and row as JSON
      --icons-dir DIR   write every icon read as a PNG
      --quiet           the table only, no trees
  fixture        create a disposable s4-test.txt and print its path
  invoke PATH (--verb V | --label TEXT | --id N) [--wait-s S]
                  run an allowlisted command on a file in a directory created by fixture
  stall PATH [--stall-ms N]
                  a build that hangs N ms (default 10000) inside the helper: it must be killed at
                  the deadline, a new helper started, and the next build answered
  crash PATH      a build during which the helper dies: noticed, restarted, next build answered
  popup PATH... [--foreign-owner] [--invoke]
                  (Windows) a main window; right-click in it shows the native popup from the
                  helper. Keys in the main window: K kill the helper, R restart it, S send a
                  stalled build, Esc quit

common options:
  --helper EXE      the helper to start (default: helper next to this exe)
  --helper-arg ARG  an argument for the helper (repeatable; fakehelper takes --noise)
  --deadline-ms N   how long a build or a submenu may take before the helper is killed (2000)
";

#[derive(Default, Clone)]
struct Opts {
    helper: Option<PathBuf>,
    helper_args: Vec<String>,
    cmd: String,
    paths: Vec<String>,
    runs: usize,
    one_helper: bool,
    together: bool,
    expand: bool,
    depth: usize,
    icons: bool,
    cmf: u32,
    json: Option<PathBuf>,
    icons_dir: Option<PathBuf>,
    quiet: bool,
    verb: Option<String>,
    label: Option<String>,
    id: Option<u32>,
    wait_s: u64,
    stall_ms: u64,
    deadline: Duration,
    foreign_owner: bool,
    invoke: bool,
}

fn parse(args: Vec<String>) -> Result<Opts, String> {
    let mut o = Opts {
        runs: 5,
        expand: true,
        depth: 3,
        icons: true,
        wait_s: 20,
        stall_ms: 10_000,
        deadline: Duration::from_millis(2000),
        ..Opts::default()
    };
    let mut extended = false;
    let mut cmf: Option<u32> = None;
    let mut it = args.into_iter();
    let num = |v: Option<String>, name: &str| -> Result<u64, String> { v.ok_or(format!("{name} needs a value"))?.parse::<u64>().map_err(|e| format!("{name}: {e}")) };
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--helper" => o.helper = Some(it.next().ok_or("--helper needs a path")?.into()),
            "--helper-arg" => o.helper_args.push(it.next().ok_or("--helper-arg needs a value")?),
            "--list" => {
                let f = it.next().ok_or("--list needs a file")?;
                let text = std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?;
                o.paths.extend(
                    text.lines()
                        .map(|l| l.split('#').next().unwrap_or("").trim())
                        .filter(|l| !l.is_empty())
                        .map(|l| l.trim_matches('"').to_string()),
                );
            }
            "--runs" => o.runs = num(it.next(), "--runs")? as usize,
            "--one-helper" => o.one_helper = true,
            "--together" => o.together = true,
            "--no-expand" => o.expand = false,
            "--depth" => o.depth = num(it.next(), "--depth")? as usize,
            "--no-icons" => o.icons = false,
            "--extended" => extended = true,
            "--cmf" => {
                let v = it.next().ok_or("--cmf needs a value")?;
                cmf = Some(u32::from_str_radix(v.trim_start_matches("0x"), 16).map_err(|e| format!("--cmf: {e}"))?);
            }
            "--json" => o.json = Some(it.next().ok_or("--json needs a file")?.into()),
            "--icons-dir" => o.icons_dir = Some(it.next().ok_or("--icons-dir needs a folder")?.into()),
            "--quiet" => o.quiet = true,
            "--verb" => o.verb = Some(it.next().ok_or("--verb needs a value")?),
            "--label" => o.label = Some(it.next().ok_or("--label needs a value")?),
            "--id" => o.id = Some(num(it.next(), "--id")? as u32),
            "--wait-s" => o.wait_s = num(it.next(), "--wait-s")?,
            "--stall-ms" => o.stall_ms = num(it.next(), "--stall-ms")?,
            "--deadline-ms" => o.deadline = Duration::from_millis(num(it.next(), "--deadline-ms")?),
            "--foreign-owner" => o.foreign_owner = true,
            "--invoke" => o.invoke = true,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ if o.cmd.is_empty() => o.cmd = a,
            _ => o.paths.push(a),
        }
    }
    o.cmf = cmf.unwrap_or(if extended { 0x100 } else { 0 });
    if o.cmd.is_empty() {
        return Err(String::new());
    }
    Ok(o)
}

fn helper_exe(o: &Opts) -> PathBuf {
    o.helper.clone().unwrap_or_else(|| {
        let me = std::env::current_exe().unwrap_or_default();
        me.with_file_name(format!("helper{}", std::env::consts::EXE_SUFFIX))
    })
}

const READY_WITHIN: Duration = Duration::from_secs(10);

fn start(o: &Opts) -> Result<Helper, String> {
    let h = Helper::start(&helper_exe(o), &o.helper_args, READY_WITHIN)?;
    eprintln!("helper pid {} ready in {:.0} ms ({} KB private)", h.pid, h.start_ms, h.ready_mem.private / 1024);
    Ok(h)
}

fn main() {
    let o = match parse(std::env::args().skip(1).collect()) {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("driver: {e}\n");
            }
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    };
    let r = match o.cmd.as_str() {
        "tree" => cmd_tree(&o),
        "fixture" => fixture::create().map(|path| println!("{}", path.display())),
        "invoke" => cmd_invoke(&o),
        "stall" => cmd_stall(&o, false),
        "crash" => cmd_stall(&o, true),
        "popup" => cmd_popup(&o),
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
    };
    if let Err(e) = r {
        eprintln!("driver: {e}");
        std::process::exit(1);
    }
}

/// Build one selection's menu: a cold build then `runs` warm ones, then fill its submenus.
/// Returns the row and the last tree. A stalled or dead helper is restarted for the next sample.
fn sample(h: &mut Helper, o: &Opts, paths: &[String], first_started: Option<Instant>) -> (Row, Option<Menu>) {
    let first = &paths[0];
    let is_dir = std::fs::metadata(first).map(|m| m.is_dir()).unwrap_or(false);
    let mut row = Row {
        kind: report::kind_of(first, is_dir),
        path: paths.join(" + "),
        ..Row::default()
    };
    if paths.len() > 1 {
        row.kind = format!("{} × {}", paths.len(), row.kind);
    }
    let mut menu = None;
    for run in 0..=o.runs {
        let id = h.next_id();
        let req = Request::Build {
            id,
            paths: paths.to_vec(),
            cmf: o.cmf,
            icons: o.icons,
            stall_ms: 0,
            crash: false,
        };
        let outcome = h.call(&req, Policy::menu(o.deadline), |_| {});
        if let Some(started) = first_started.filter(|_| run == 0) {
            row.first_attempt_ms = Some(ms(started.elapsed()));
        }
        match outcome {
            Outcome::Answer {
                resp: Response::Tree {
                    menu: m,
                    times,
                    mem_before,
                    mem_after,
                    ..
                },
                rtt,
                ..
            } => {
                if run == 0 && first_started.is_some() {
                    row.first_click_ms = row.first_attempt_ms;
                    row.cold_ms = Some(times.total_ms);
                    row.mem_delta = Some(mem_after.private as i64 - mem_before.private as i64);
                    eprintln!(
                        "  cold: bind {:.0} ms, query {:.0} ms, walk {:.0} ms, private {} → {} KiB",
                        times.bind_ms,
                        times.query_ms,
                        times.walk_ms,
                        mem_before.private / 1024,
                        mem_after.private / 1024,
                    );
                } else {
                    row.warm_ms.push(times.total_ms);
                    row.rtt_ms.push(ms(rtt));
                }
                menu = Some(m);
            }
            Outcome::Answer {
                resp: Response::Error { during, message, .. },
                ..
            } => {
                row.error = Some(format!("{during}: {message}"));
                return (row, None);
            }
            other => {
                row.error = Some(describe(&other, o.deadline));
                restart(h);
                return (row, None);
            }
        }
    }
    let Some(mut m) = menu else { return (row, None) };
    if o.expand {
        if let Err(e) = fill(h, o, &mut m, &mut row.expand_ms) {
            row.error = Some(e);
            row.counts = tree::count(&m.items);
            return (row, Some(m));
        }
    }
    row.counts = tree::count(&m.items);
    let id = h.next_id();
    let _ = h.call(&Request::Release { id }, Policy::housekeeping(), |_| {});
    (row, Some(m))
}

/// Fill the kept menu's submenus level by level (a submenu's own submenus are known only once it
/// is filled), down to `o.depth`. A stalled or dead helper is restarted and the error returned.
fn fill(h: &mut Helper, o: &Opts, m: &mut Menu, times: &mut Vec<f64>) -> Result<(), String> {
    loop {
        let todo = tree::unfilled_paths(&m.items, o.depth);
        let mut progress = false;
        for path in todo {
            let id = h.next_id();
            match h.call(
                &Request::Expand {
                    id,
                    path: path.clone(),
                    icons: o.icons,
                },
                Policy::menu(o.deadline),
                |_| {},
            ) {
                Outcome::Answer {
                    resp: Response::Submenu { filled, .. },
                    ..
                } => {
                    times.push(filled.ms);
                    progress |= tree::insert_filled(&mut m.items, &path, filled);
                }
                Outcome::Answer {
                    resp: Response::Error { message, .. },
                    ..
                } => eprintln!("  submenu {path:?}: {message}"),
                other => {
                    let e = format!("submenu {path:?}: {}", describe(&other, o.deadline));
                    restart(h);
                    return Err(e);
                }
            }
        }
        if !progress {
            return Ok(());
        }
    }
}

fn describe(o: &Outcome, deadline: Duration) -> String {
    match o {
        Outcome::Answer { resp, .. } => format!("unexpected answer {resp:?}"),
        Outcome::Killed { after, kill_ms } => format!("no answer in {} ms: helper killed after {:.0} ms (kill took {kill_ms:.0} ms)", deadline.as_millis(), ms(*after)),
        Outcome::Died { after, exit } => format!("helper died after {:.0} ms ({})", ms(*after), exit.as_deref().unwrap_or("?")),
        Outcome::SendFailed(e) => e.clone(),
    }
}

fn restart(h: &mut Helper) {
    match h.restart(READY_WITHIN) {
        Ok(()) => eprintln!("  helper restarted: pid {} ready in {:.0} ms", h.pid, h.start_ms),
        Err(e) => eprintln!("  helper restart failed: {e}"),
    }
}

fn cmd_tree(o: &Opts) -> Result<(), String> {
    if o.paths.is_empty() {
        return Err("tree needs at least one path".into());
    }
    let selections: Vec<Vec<String>> = if o.together {
        if !report::same_parent(&o.paths) {
            return Err("--together: the paths must share one folder".into());
        }
        vec![o.paths.clone()]
    } else {
        o.paths.iter().map(|p| vec![p.clone()]).collect()
    };
    let mut rows = Vec::new();
    let mut menus = Vec::new();
    let mut shared: Option<Helper> = None;
    let mut noise = 0;
    let mut stale = 0;
    for (n, sel) in selections.iter().enumerate() {
        eprintln!("[{}/{}] {}", n + 1, selections.len(), sel.join(" + "));
        let first_started = (!o.one_helper || shared.as_ref().is_none_or(|h| !h.alive)).then(Instant::now);
        let mut h = match shared.take() {
            Some(h) if o.one_helper && h.alive => h,
            _ => match start(o) {
                Ok(h) => h,
                Err(e) => {
                    rows.push(Row {
                        kind: "?".into(),
                        path: sel.join(" + "),
                        first_attempt_ms: first_started.map(|started| ms(started.elapsed())),
                        error: Some(e),
                        ..Row::default()
                    });
                    continue;
                }
            },
        };
        let (row, menu) = sample(&mut h, o, sel, first_started);
        if let Some(m) = &menu {
            if !o.quiet {
                println!("\n{} — {} ({} ids taken, IContextMenu2 {}, IContextMenu3 {})", row.kind, row.path, m.taken, m.has_cm2, m.has_cm3);
                print!("{}", tree::render(&m.items));
            }
            if let Some(dir) = &o.icons_dir {
                write_icons(dir, n, &m.items);
            }
            menus.push(m.clone());
        }
        rows.push(row);
        noise += h.noise.len();
        stale += h.stale;
        if o.one_helper {
            h.noise.clear();
            h.stale = 0;
            shared = Some(h);
        } else {
            h.quit();
        }
    }
    if let Some(h) = shared {
        h.quit();
    }
    println!("\n{}", report::table(&rows));
    print!("{}", report::summary(&rows));
    println!("- Lines from the helper that were not protocol (extensions printing): {noise}; stale answers: {stale}");
    if let Some(f) = &o.json {
        let doc = serde_json::json!({ "rows": rows, "menus": menus, "cmf": o.cmf, "runs": o.runs });
        std::fs::write(f, serde_json::to_string_pretty(&doc).unwrap_or_default()).map_err(|e| format!("{}: {e}", f.display()))?;
    }
    Ok(())
}

fn write_icons(dir: &Path, sample: usize, items: &[tree::Item]) {
    let _ = std::fs::create_dir_all(dir);
    for it in items {
        if let Some(icon) = &it.icon {
            if let Some(px) = s4_menu::b64::decode(&icon.rgba_b64) {
                if px.len() == (icon.w * icon.h * 4) as usize {
                    let name: String = it.label.text.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(40).collect();
                    let f = dir.join(format!("{sample:02}-{:04}-{name}-{:?}.png", it.id, icon.alpha).to_lowercase());
                    let _ = std::fs::write(f, s4_menu::pixels::png_rgba(icon.w, icon.h, &px));
                }
            }
        }
        if let Some(f) = it.sub.as_ref().and_then(|s| s.filled.as_ref()) {
            write_icons(dir, sample, &f.items);
        }
    }
}

fn authorize_fixture(o: &Opts) -> Result<(Opts, CheckedFile), String> {
    let [path] = o.paths.as_slice() else { return Err("invoke takes exactly one test file".into()) };
    let path = Path::new(path);
    let dir = path.parent().ok_or("invoke needs a fixture file created by driver fixture")?;
    let fixture = Fixture::open(dir).map_err(|e| format!("invoke runs only on a test file: {e}"))?;
    let checked = fixture.check(path)?;
    let mut options = o.clone();
    options.helper_args.extend(["--fixture".into(), dir.to_string_lossy().into_owned()]);
    Ok((options, checked))
}

fn cmd_invoke(o: &Opts) -> Result<(), String> {
    if o.verb.is_none() && o.label.is_none() && o.id.is_none() {
        return Err("invoke needs --verb, --label or --id".into());
    }
    let (authorized, checked) = authorize_fixture(o)?;
    if o.verb.as_deref().is_some_and(|verb| !checked.allows(verb)) {
        return Err("command has no allowlisted canonical verb for this fixture type".into());
    }
    let mut h = start(&authorized)?;
    let id = h.next_id();
    let mut m = match h.call(
        &Request::Build {
            id,
            paths: o.paths.clone(),
            cmf: o.cmf,
            icons: false,
            stall_ms: 0,
            crash: false,
        },
        Policy::menu(o.deadline),
        |_| {},
    ) {
        Outcome::Answer {
            resp: Response::Tree { menu, .. }, ..
        } => menu,
        Outcome::Answer { resp, .. } => return Err(format!("build: {resp:?}")),
        other => return Err(describe(&other, o.deadline)),
    };
    // the command may sit in a submenu: fill them on the same kept menu, so its ids stay live
    fill(&mut h, o, &mut m, &mut Vec::new())?;
    let item = match o.id {
        Some(id) => tree::find_id(&m.items, id),
        None => tree::find_command(&m.items, o.verb.as_deref(), o.label.as_deref()),
    }
    .ok_or("no such command in the menu (run `tree` on the file to see what is there)")?;
    if !item.verb.as_deref().is_some_and(|verb| checked.allows(verb)) {
        return Err("command has no allowlisted canonical verb for this fixture type".into());
    }
    println!("invoking [{}] {} (verb {:?})", item.id, item.label.text, item.verb);
    let id = h.next_id();
    let out = h.call(&Request::Invoke { id, cmd: item.id }, Policy::invoke(Duration::from_secs(2)), |d| {
        println!("…the command has not returned after {:.0} ms (not killed: a third-party command is never killed)", ms(d))
    });
    match out {
        Outcome::Answer {
            resp: Response::Invoked { verb, ms: took, .. },
            rtt,
            ..
        } => println!("invoked: verb {verb:?}, InvokeCommand took {took:.0} ms, round trip {:.0} ms", ms(rtt)),
        Outcome::Answer { resp, .. } => return Err(format!("invoke: {resp:?}")),
        other => return Err(describe(&other, o.deadline)),
    }
    if o.wait_s > 0 {
        println!("keeping the helper alive {} s (a command's window may live in the helper's process)…", o.wait_s);
        std::thread::sleep(Duration::from_secs(o.wait_s));
    }
    let id = h.next_id();
    let _ = h.call(&Request::Release { id }, Policy::housekeeping(), |_| {});
    h.quit();
    Ok(())
}

/// A build that stalls (or crashes) in the helper: it must be killed at the deadline (or noticed),
/// a new helper started, and the next build answered. Prints one line per step.
fn cmd_stall(o: &Opts, crash: bool) -> Result<(), String> {
    let [path] = o.paths.as_slice() else { return Err("stall and crash take exactly one path".into()) };
    let mut h = start(o)?;
    let old_pid = h.pid;
    let id = h.next_id();
    let req = Request::Build {
        id,
        paths: vec![path.clone()],
        cmf: o.cmf,
        icons: o.icons,
        stall_ms: if crash { 0 } else { o.stall_ms },
        crash,
    };
    let out = h.call(&req, Policy::menu(o.deadline), |_| {});
    let expected = matches!((&out, crash), (Outcome::Killed { .. }, false) | (Outcome::Died { .. }, true));
    println!("1. {} build: {}", if crash { "crashing" } else { "stalled" }, describe(&out, o.deadline));
    if !expected {
        return Err("the helper was not killed / not seen to die as expected".into());
    }
    let alive = process_alive(old_pid);
    println!("2. old helper pid {old_pid} still running: {}", alive.map(|a| a.to_string()).unwrap_or("unknown".into()));
    let t = std::time::Instant::now();
    h.restart(READY_WITHIN)?;
    println!("3. new helper pid {} ready in {:.0} ms (restart call {:.0} ms)", h.pid, h.start_ms, ms(t.elapsed()));
    let id = h.next_id();
    match h.call(
        &Request::Build {
            id,
            paths: vec![path.clone()],
            cmf: o.cmf,
            icons: o.icons,
            stall_ms: 0,
            crash: false,
        },
        Policy::menu(o.deadline),
        |_| {},
    ) {
        Outcome::Answer {
            resp: Response::Tree { menu, times, .. },
            rtt,
            ..
        } => {
            println!(
                "4. next build answered: {} entries, {:.0} ms in the helper, {:.0} ms round trip",
                tree::count(&menu.items).entries,
                times.total_ms,
                ms(rtt)
            );
        }
        other => return Err(format!("4. next build failed: {}", describe(&other, o.deadline))),
    }
    h.quit();
    Ok(())
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> Option<bool> {
    // a reaped process has no /proc entry; a zombie would still have one but we reap on kill
    Some(Path::new(&format!("/proc/{pid}")).exists())
}

#[cfg(windows)]
fn process_alive(pid: u32) -> Option<bool> {
    s4_menu::win::process_alive(pid)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process_alive(_pid: u32) -> Option<bool> {
    None
}

#[cfg(windows)]
fn cmd_popup(o: &Opts) -> Result<(), String> {
    if o.paths.is_empty() {
        return Err("popup needs a path".into());
    }
    let (authorized, _checked);
    let opts = if o.invoke {
        (authorized, _checked) = authorize_fixture(o)?;
        &authorized
    } else {
        o
    };
    let h = start(opts)?;
    s4_menu::win::mainwin::run(h, o.paths.clone(), o.cmf, o.foreign_owner, o.invoke, o.deadline)
}

#[cfg(not(windows))]
fn cmd_popup(_o: &Opts) -> Result<(), String> {
    Err("popup needs Windows (a real window and the native menu)".into())
}
