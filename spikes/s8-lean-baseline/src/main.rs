//! Spike S8, headless half: the toolkit's `dirlist` on generated folders of 1,000 and 100,000
//! entries. Measures the read, the heap held by the entries, building a `Listing`, re-sorting and
//! filtering it, and the process's resident memory. No window: first-frame time, memory at 3 s
//! and scroll frame times need the host and are left for the Windows run.
//!
//! Run: `cargo run --release -- [scratch-folder]` (default: a folder under the system temp).

use mdshared_app::dirlist::{self, Column, Listing, Sort};
use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

/// Counts the bytes the program holds on the heap, so a structure's cost is measured, not guessed.
struct Counting;
static HELD: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        HELD.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HELD.fetch_sub(l.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        HELD.fetch_add(new as isize - l.size() as isize, Ordering::Relaxed);
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn held() -> isize {
    HELD.load(Ordering::Relaxed)
}

#[cfg(target_os = "linux")]
fn resident_mib() -> Option<f64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .map(|kib| kib / 1024.0)
}

#[cfg(windows)]
fn resident_mib() -> Option<f64> {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = size;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.WorkingSetSize as f64 / (1024.0 * 1024.0))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn resident_mib() -> Option<f64> {
    None
}

fn print_resident_memory(when: &str) {
    match resident_mib() {
        Some(mib) => println!("process resident memory {when}: {mib:.1} MiB"),
        None => println!("process resident memory {when}: unavailable"),
    }
}

/// File names shaped like a real Downloads or photo folder: camera names, documents with spaces,
/// numbered copies, a few folders, a few hidden files, and some non-ASCII names.
fn name(i: usize) -> (String, bool) {
    let words = ["report", "Invoice", "notes", "Résumé", "holiday photos", "project-plan", "data", "Ölçüm"];
    let exts = ["jpg", "pdf", "docx", "png", "txt", "zip", "mp4", "xlsx", "md", "rs"];
    match i % 20 {
        0 => (format!("Folder {i}"), true),
        1 => (format!(".hidden-{i}"), false),
        2..=7 => (format!("IMG_2026{:04}_{:06}.{}", i % 1231, i, exts[i % 2]), false),
        _ => (
            format!("{} ({}) {}.{}", words[i % words.len()], i, i % 97, exts[i % exts.len()]),
            false,
        ),
    }
}

fn generate(dir: &Path, n: usize) {
    if dir.exists() {
        std::fs::remove_dir_all(dir).unwrap();
    }
    std::fs::create_dir_all(dir).unwrap();
    for i in 0..n {
        let (nm, folder) = name(i);
        let p = dir.join(nm);
        if folder {
            std::fs::create_dir(&p).unwrap();
        } else {
            // a few bytes, so sizes differ and sorting by size has work to do
            std::fs::write(&p, vec![b'x'; i % 4096]).unwrap();
        }
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn measure(dir: &Path, n: usize) {
    let t = Instant::now();
    generate(dir, n);
    let gen_ms = ms(t.elapsed());

    // Five reads; the first after generating is already warm in the page cache (no root to drop
    // it here), so all five are warm reads. Cold reads are part of the Windows run.
    let mut reads = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let e = dirlist::read(dir, &|| false);
        reads.push(ms(t.elapsed()));
        assert_eq!(e.len(), n);
    }

    let before = held();
    let entries = dirlist::read(dir, &|| false);
    let entries_bytes = held() - before;

    let before = held();
    let t = Instant::now();
    let mut listing = Listing::new();
    let _ = listing.set_folder(Some(dir.to_path_buf()));
    let _ = listing.set_entries(entries);
    let set_ms = ms(t.elapsed());
    let listing_extra = held() - before; // the index and the order on top of the entries

    let mut sorts = Vec::new();
    for column in [Column::Size, Column::Modified, Column::Kind, Column::Name] {
        let t = Instant::now();
        let _ = listing.set_sort(Sort { column, descending: true });
        sorts.push((column, ms(t.elapsed())));
    }
    let t = Instant::now();
    let _ = listing.set_filter("report");
    let filter_ms = ms(t.elapsed());
    let shown = listing.visible().count();
    let _ = listing.set_filter("");

    // what a smaller entry (PLAN §5.3, F1b) would hold: one folder path, names in one arena,
    // size + two times + kind + flags as plain integers
    let names: usize = listing.all().iter().map(|e| e.name.len()).sum();
    let compact = names + n * (4 + 8 + 8 + 8 + 2);

    println!("\n## {n} entries");
    println!("generate: {gen_ms:.0} ms (not part of the baseline)");
    println!(
        "dirlist::read, warm, 5 runs: median {:.1} ms (min {:.1}, max {:.1})",
        median(reads.clone()),
        reads.iter().cloned().fold(f64::MAX, f64::min),
        reads.iter().cloned().fold(0.0, f64::max)
    );
    println!(
        "heap held by Vec<Entry>: {:.2} MB = {:.0} bytes per entry",
        entries_bytes as f64 / 1e6,
        entries_bytes as f64 / n as f64
    );
    println!(
        "Listing::set_entries: {set_ms:.1} ms, plus {:.2} MB for its index and order ({:.0} bytes per entry)",
        listing_extra as f64 / 1e6,
        listing_extra as f64 / n as f64
    );
    for (c, t) in &sorts {
        println!("set_sort {c:?} descending: {t:.1} ms");
    }
    println!("set_filter \"report\": {filter_ms:.1} ms, {shown} shown");
    println!(
        "names alone: {:.2} MB; a compact entry would hold about {:.2} MB ({:.0} bytes per entry)",
        names as f64 / 1e6,
        compact as f64 / 1e6,
        compact as f64 / n as f64
    );
    print_resident_memory("now");
    drop(listing);
    std::fs::remove_dir_all(dir).unwrap();
}

fn main() {
    let base: PathBuf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("mdfile-s8"));
    println!("# S8 headless baseline: toolkit dirlist at 745a073");
    println!("scratch: {}", base.display());
    print_resident_memory("at start");
    for n in [1_000, 100_000] {
        measure(&base.join(format!("n{n}")), n);
    }
    let _ = std::fs::remove_dir(&base);
}
