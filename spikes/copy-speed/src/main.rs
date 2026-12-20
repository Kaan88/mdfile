#![allow(dead_code)]
// rustyfiles 2916fe12, files compiled unmodified; the app parts around them are stubs below.
#[path = "../ext/rustyfiles/crates/rf-win/src/fastcopy.rs"] mod fastcopy;
#[path = "../ext/rustyfiles/crates/rf-win/src/journal.rs"] mod journal;
#[path = "../ext/rustyfiles/crates/rf-win/src/wide.rs"] mod wide;
mod drives {
    use std::path::Path;
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DiskKind { Hdd, SataSsd, NvmeSsd, DramlessSsd, UsbStick, Network, Unknown }
    pub fn is_network_path(_: &Path) -> bool { false }
    pub fn label_and_fs_of(_: &Path) -> Option<(String, String)> { None }
    pub fn disk_kind(_: &Path) -> DiskKind { DiskKind::NvmeSsd }
    pub fn space_of(p: &Path) -> Option<(u64, u64)> {
        let w = crate::wide::wide(p); let (mut f, mut t) = (0u64, 0u64);
        unsafe { windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(windows::core::PCWSTR(w.as_ptr()), Some(&mut f), Some(&mut t), None) }.ok()?;
        Some((f, t))
    }
}
mod shell { pub fn notify_updated(_: &std::path::Path) {} }
mod fastdelete { pub fn remove_verified(_: &[std::path::PathBuf], _: &[std::path::PathBuf]) -> bool { unreachable!() } }
mod engine_guard {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Op { Copy, Move }
    #[derive(Debug)] pub struct NoShellEngine { pub op: Op }
    #[derive(Debug)] pub struct PartlyDone { pub op: Op, pub left: Option<usize> }
    impl std::fmt::Display for NoShellEngine { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "no shell") } }
    impl std::fmt::Display for PartlyDone { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "partly") } }
    impl std::error::Error for NoShellEngine {} impl std::error::Error for PartlyDone {}
}
mod fileops {
    use std::{path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::*}};
    #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Transfer { Copy, Move }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum NoRoom { Retry, Anyway, Cancel }
    #[derive(Default)] pub struct ByteProgress { d: AtomicU64, t: AtomicU64 }
    impl ByteProgress { pub fn set(&self, d: u64, t: u64) { self.t.store(t, Ordering::Relaxed); self.d.store(d.min(t), Ordering::Relaxed) } }
    pub struct Tracker {
        pub bytes: Arc<ByteProgress>, pub on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>, pub cancel: Arc<AtomicBool>,
        pub results: Mutex<Vec<(PathBuf, PathBuf)>>, pub paused: Arc<AtomicBool>, pub limit: AtomicU64,
        pub ask: Option<Box<dyn Fn(&[crate::fastcopy::Conflict]) -> Option<Vec<crate::fastcopy::Resolve>> + Send + Sync>>,
        pub no_room: Option<Box<dyn Fn(&Path, u64, u64) -> NoRoom + Send + Sync>>,
    }
    impl Tracker {
        pub fn new(on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>, cancel: Arc<AtomicBool>) -> Self {
            Self { bytes: Default::default(), on_progress, cancel, results: Default::default(), paused: Default::default(), limit: Default::default(), ask: None, no_room: None }
        }
        pub fn verify_mode(&self) -> crate::fastcopy::Verify { crate::fastcopy::Verify::Off }
        pub fn set_verify(&self, _: crate::fastcopy::Verify) {}
    }
    pub fn transfer_tracked(_: Transfer, _: &[PathBuf], _: &Path, _: Arc<Tracker>) -> anyhow::Result<bool> { panic!("fell back to the shell engine") }
    pub fn refuse_into_own_folder(_: &[PathBuf], _: &Path) -> anyhow::Result<()> { Ok(()) }
}

use std::{collections::HashMap, io::Write, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::*}, time::{Duration, Instant}};
use windows::{core::PCWSTR, Win32::{Storage::FileSystem::*, System::Com::*, UI::Shell::*}};
use wide::{long_path, wide as w16};

fn shell_engine(src: &Path, dst: &Path) -> anyhow::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(FOF_NO_UI)?;
        let s: IShellItem = SHCreateItemFromParsingName(PCWSTR(w16(src).as_ptr()), None)?;
        let d: IShellItem = SHCreateItemFromParsingName(PCWSTR(w16(dst).as_ptr()), None)?;
        op.CopyItem(&s, &d, PCWSTR::null(), None)?;
        op.PerformOperations()?;
        anyhow::ensure!(!op.GetAnyOperationsAborted()?.as_bool(), "aborted");
    }
    Ok(())
}

fn walk(src: &Path, to: &Path) -> std::io::Result<(Vec<PathBuf>, Vec<(PathBuf, PathBuf, u64)>)> {
    let (mut dirs, mut files) = (vec![to.to_path_buf()], vec![]);
    let mut st = vec![(src.to_path_buf(), to.to_path_buf())];
    while let Some((a, b)) = st.pop() {
        for e in std::fs::read_dir(&a)? { let e = e?; let m = e.metadata()?; let (x, y) = (e.path(), b.join(e.file_name()));
            if m.is_dir() { dirs.push(y.clone()); st.push((x, y)) } else { files.push((x, y, m.len())) } }
    }
    Ok((dirs, files))
}
/// Big files first, then one from each folder in turn.
fn spread(files: Vec<(PathBuf, PathBuf, u64)>) -> Vec<(PathBuf, PathBuf, u64)> {
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    let mut k: Vec<_> = files.into_iter().map(|f| { let n = seen.entry(f.1.parent().unwrap().into()).or_default(); *n += 1;
        let key = if f.2 >= 8 << 20 { (0, usize::MAX - f.2 as usize) } else { (1, *n) }; (key, f) }).collect();
    k.sort_by_key(|x| x.0); k.into_iter().map(|x| x.1).collect()
}
unsafe extern "system" fn cb(_: *const COPYFILE2_MESSAGE, ctx: *const core::ffi::c_void) -> COPYFILE2_MESSAGE_ACTION {
    unsafe { (*(ctx as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) }; COPYFILE2_PROGRESS_CONTINUE
}
fn cf2(a: &Path, b: &Path, ctx: &AtomicU64) -> windows::core::Result<()> {
    let p = COPYFILE2_EXTENDED_PARAMETERS { dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32, dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
        pfCancel: std::ptr::null_mut(), pProgressRoutine: Some(cb), pvCallbackContext: ctx as *const _ as *mut _ };
    unsafe { CopyFile2(PCWSTR(long_path(a).as_ptr()), PCWSTR(long_path(b).as_ptr()), Some(&p)) }
}
/// `safe` = PLAN 5.4: plan flushed to a journal first, temporary name, rename without replace, checksummed line per file.
fn ours(src: &Path, dst: &Path, threads: usize, safe: Option<&Path>) -> anyhow::Result<()> {
    let (dirs, files) = walk(src, &dst.join(src.file_name().unwrap()))?;
    let files = if threads > 1 { spread(files) } else { files };
    let jr = match safe { None => None, Some(dir) => {
        let p = dir.join(format!("ours-{}.journal", std::process::id()));
        let mut w = journal::Writer::create(&p)?;
        for d in &dirs { w.record(&["D", &d.to_string_lossy()])? }
        for (a, b, n) in &files { w.record(&["J", &n.to_string(), &a.to_string_lossy(), &b.to_string_lossy()])? }
        w.sync()?; Some((Mutex::new((w, Instant::now())), p)) } };
    for d in &dirs { std::fs::create_dir(d)? }
    let (next, ctx, bad) = (AtomicUsize::new(0), AtomicU64::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| for _ in 0..threads { s.spawn(|| loop {
        let i = next.fetch_add(1, Ordering::Relaxed); let Some((a, b, _)) = files.get(i) else { return };
        let ok = if let Some((j, _)) = &jr {
            let mut n = b.file_name().unwrap().to_os_string(); n.push(".~mdfile-part"); let t = b.with_file_name(n);
            let r = cf2(a, &t, &ctx).and_then(|_| unsafe { MoveFileExW(PCWSTR(long_path(&t).as_ptr()), PCWSTR(long_path(b).as_ptr()), MOVE_FILE_FLAGS(0)) });
            let mut g = j.lock().unwrap(); let _ = g.0.record(&["F", &i.to_string()]);
            if g.1.elapsed() >= Duration::from_millis(250) { let _ = g.0.sync(); g.1 = Instant::now(); }
            r } else { cf2(a, b, &ctx) };
        if ok.is_err() { bad.fetch_add(1, Ordering::Relaxed); }
    }); });
    if let Some((j, p)) = jr { j.lock().unwrap().0.sync()?; drop(j); std::fs::remove_file(p)?; }
    anyhow::ensure!(bad.into_inner() == 0, "failures"); Ok(())
}
fn rusty(src: &Path, dst: &Path, jdir: &Path) -> anyhow::Result<()> {
    fastcopy::set_journal_dir(jdir.into());
    let t = Arc::new(fileops::Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false))));
    anyhow::ensure!(fastcopy::transfer(fileops::Transfer::Copy, &[src.into()], dst, t)?, "cancelled"); Ok(())
}
fn peak() -> u64 { use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess}; let mut c = PROCESS_MEMORY_COUNTERS::default();
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size_of::<PROCESS_MEMORY_COUNTERS>() as u32).unwrap() }; c.PeakPagefileUsage as u64 }

fn sum(root: &Path) -> (usize, u64, u64) { // files, bytes, order-independent name+content checksum
    let (_, f) = walk(root, Path::new("")).unwrap(); let next = AtomicUsize::new(0); let h = AtomicU64::new(0);
    std::thread::scope(|s| for _ in 0..16 { s.spawn(|| while let Some((a, b, _)) = f.get(next.fetch_add(1, Ordering::Relaxed)) {
        let mut x = crc32fast::Hasher::new(); x.update(b.to_string_lossy().as_bytes()); x.update(&std::fs::read(a).unwrap()); h.fetch_add(x.finalize() as u64, Ordering::Relaxed); }); });
    (f.len(), f.iter().map(|x| x.2).sum(), h.into_inner())
}
fn make(root: &Path) {
    let mut s = 0x9E3779B97F4A7C15u64; let mut r = move || { s ^= s << 13; s ^= s >> 7; s ^= s << 17; s };
    let mut file = |p: PathBuf, n: usize| { let mut v = Vec::with_capacity(n + 8); while v.len() < n { v.extend_from_slice(&r().to_le_bytes()) } v.truncate(n); std::fs::File::create(p).unwrap().write_all(&v).unwrap() };
    for d in 0..100 { let p = root.join(format!("small/d{d:03}")); std::fs::create_dir_all(&p).unwrap(); for i in 0..100 { file(p.join(format!("f{i:03}.txt")), 4096) } }
    std::fs::create_dir_all(root.join("onefolder")).unwrap(); for i in 0..10000 { file(root.join(format!("onefolder/f{i:05}.txt")), 4096) }
    // mixed: documents and photos, 2,000 files, about 1 GB
    for d in 0..20 { let p = root.join(format!("mixed/d{d:02}")); std::fs::create_dir_all(&p).unwrap(); for i in 0..100 { file(p.join(format!("f{i:03}.bin")), [2_000, 15_000, 60_000, 250_000, 2_200_000][i % 5]) } }
    std::fs::create_dir_all(root.join("big")).unwrap(); for i in 0..2 { file(root.join(format!("big/v{i}.bin")), 1 << 30) }
}

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect(); let p = |i: usize| PathBuf::from(&a[i]);
    match a[1].as_str() {
        "make" => make(&p(2)),
        "one" => { let (s, d, j) = (p(3), p(4), p(5)); let t = Instant::now();
            match a[2].as_str() { "explorer" => shell_engine(&s, &d)?, "rustyfiles" => rusty(&s, &d, &j)?, "one-at-a-time" => ours(&s, &d, 1, None)?,
                "parallel8" => ours(&s, &d, 8, None)?, "parallel16" => ours(&s, &d, 16, None)?, "ours-safe16" => ours(&s, &d, 16, Some(&j))?, "ours-safe8" => ours(&s, &d, 8, Some(&j))?, x => panic!("{x}") }
            println!("{} {}", t.elapsed().as_micros(), peak()); }
        "run" => { // run <src root> <dst root> <journal dir> <rounds> <sets,> <engines,>
            let (root, dst, j, rounds) = (p(2), p(3), p(4), a[5].parse::<usize>()?); let eng: Vec<&str> = a[7].split(',').collect();
            for set in a[6].split(',') { let src = root.join(set); let want = sum(&src); // also warms the cache
                let mut res: HashMap<&str, Vec<(f64, f64)>> = HashMap::new();
                for r in 0..=rounds { for k in 0..eng.len() { let e = eng[(k + r) % eng.len()];
                    let out = dst.join(format!("{set}-{r}-{e}")); std::fs::create_dir_all(&out)?;
                    let (ms, mb) = if e == "robocopy" { let t = Instant::now();
                        let c = std::process::Command::new("robocopy").arg(&src).arg(out.join(set)).args(["/E", "/MT:16", "/NFL", "/NDL", "/NJH", "/NJS", "/NP", "/R:0"]).output()?;
                        anyhow::ensure!(c.status.code().unwrap_or(99) < 8, "robocopy"); (t.elapsed().as_secs_f64() * 1e3, f64::NAN)
                    } else if e == "fastcopy" { let t = Instant::now();
                        let c = std::process::Command::new(std::env::var("FCP")?).args(["/cmd=diff", "/log=FALSE", "/filelog=FALSE", "/verify=FALSE", "/speed=full"]).arg(&src).arg(format!("/to={}\\", out.display())).stdin(std::process::Stdio::null()).output()?;
                        anyhow::ensure!(c.status.success(), "fastcopy {}", String::from_utf8_lossy(&c.stdout)); (t.elapsed().as_secs_f64() * 1e3, f64::NAN)
                    } else { let c = std::process::Command::new(&a[0]).args(["one", e]).arg(&src).arg(&out).arg(&j).output()?;
                        let s = String::from_utf8_lossy(&c.stdout).into_owned(); anyhow::ensure!(c.status.success(), "{e}: {}", String::from_utf8_lossy(&c.stderr));
                        let v: Vec<f64> = s.split_whitespace().map(|x| x.parse().unwrap()).collect(); (v[0] / 1e3, v[1] / 1048576.0) };
                    // every copy is compared with the source by content in the warm-up round, by count and size after that
                    if r == 0 { anyhow::ensure!(sum(&out.join(set)) == want, "{e}: copy differs") }
                    else { let (_, f) = walk(&out.join(set), Path::new(""))?; anyhow::ensure!((f.len(), f.iter().map(|x| x.2).sum::<u64>()) == (want.0, want.1), "{e}: count"); res.entry(e).or_default().push((ms, mb)); }
                    std::fs::remove_dir_all(&out)?; std::thread::sleep(Duration::from_millis(700));
                } }
                println!("\n{set}: {} files, {:.0} MB -> {}  ({rounds} rounds)", want.0, want.1 as f64 / 1e6, dst.display());
                for e in &eng { let mut v: Vec<f64> = res[e].iter().map(|x| x.0).collect(); v.sort_by(f64::total_cmp);
                    println!("  {e:14} median {:8.0} ms   min {:8.0}   max {:8.0}   peak mem {:5.1} MB", v[v.len() / 2], v[0], v[v.len() - 1], res[e].iter().map(|x| x.1).fold(0.0, f64::max)); }
            } }
        _ => panic!(),
    }
    Ok(())
}
