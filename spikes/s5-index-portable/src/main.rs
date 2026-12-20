//! Spike S5, portable half: Sprawl's `CompactIndex` and query language, unchanged but for the
//! local-time shim, built from a walk of a real Linux tree. Measures the walk, the build, the
//! bytes an item costs, the query times, and a first try at the saved file the service would
//! map (flat arrays written back to back).
//!
//! Run: `TZ=UTC cargo run --release -- [root ...]` (default: `/`, staying on one file system).

use s5_index_portable::compact::{CompactIndex, SortBy};
use s5_index_portable::query::Query;
use s5_index_portable::{attr, Node, ScanMethod, Tree};
use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::Metadata;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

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

#[cfg(unix)]
fn allocated(m: &Metadata) -> u64 { m.blocks() * 512 }

#[cfg(windows)]
fn allocated(m: &Metadata) -> u64 { m.len() }

/// A plain single-threaded walk into Sprawl's `Tree` shape. Links are recorded, not followed;
/// other file systems (proc, sys, overlays) are not entered.
fn walk(root: &Path) -> Tree {
    #[cfg(unix)]
    let dev = std::fs::symlink_metadata(root).map(|m| m.dev()).unwrap_or(0);
    let mut t = Tree { root_path: root.to_path_buf(), method: ScanMethod::Walk, ..Default::default() };
    t.nodes.push(Node { name: root.to_string_lossy().into_owned(), is_dir: true, ..Default::default() });
    let mut stack = vec![(0usize, root.to_path_buf())];
    while let Some((at, dir)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            t.errors += 1;
            continue;
        };
        for e in rd.flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                t.errors += 1;
                continue;
            };
            let name = e.file_name().to_string_lossy().into_owned();
            let link = m.file_type().is_symlink();
            #[cfg(windows)]
            let link = link || m.file_attributes() & attr::REPARSE_POINT != 0;
            let is_dir = m.is_dir() && !link;
            let mut attributes = 0;
            if name.starts_with('.') {
                attributes |= attr::HIDDEN;
            }
            if link {
                attributes |= attr::REPARSE_POINT;
            }
            if m.permissions().readonly() {
                attributes |= attr::READONLY;
            }
            let i = t.nodes.len();
            t.nodes.push(Node {
                name,
                is_dir,
                size: if is_dir { 0 } else { m.len() },
                allocated: allocated(&m),
                modified: m.modified().ok(),
                attributes,
                parent: Some(at),
                ..Default::default()
            });
            t.nodes[at].children.push(i);
            #[cfg(unix)]
            let same_volume = m.dev() == dev;
            #[cfg(windows)]
            let same_volume = true; // NTFS mount points are reparse points.
            if is_dir && same_volume {
                stack.push((i, e.path()));
            }
        }
    }
    t.compute_totals();
    t
}

/// `copies` copies of `t` side by side under one root, to reach the size of a well-used PC's
/// drive (3 to 4 million names) from a smaller real tree.
fn replicate(t: &Tree, copies: usize, limit: usize) -> Tree {
    let mut out = Tree { root_path: t.root_path.clone(), method: ScanMethod::Walk, ..Default::default() };
    out.nodes.push(Node { name: t.nodes[0].name.clone(), is_dir: true, ..Default::default() });
    for c in 0..copies {
        let base = out.nodes.len();
        let take = t.nodes.len().min(limit - base);
        if take == 0 { break; }
        for (i, n) in t.nodes.iter().take(take).enumerate() {
            let mut m = n.clone();
            m.children = n.children.iter().filter(|&&k| k < take).map(|&k| k + base).collect();
            if i == 0 {
                m.name = format!("copy{c}");
                m.parent = Some(0);
            } else {
                m.parent = n.parent.map(|p| p + base);
            }
            out.nodes.push(m);
        }
        out.nodes[0].children.push(base);
    }
    out.compute_totals();
    out
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The arrays a saved index would hold, written back to back, as a first estimate of the file the
/// service maps. Uses only the public accessors, so it is an upper bound on what the real layout
/// (the private arrays as they are) would take.
fn save(ix: &CompactIndex, to: &Path) -> std::io::Result<u64> {
    use std::io::Write;
    let n = ix.len() as u32;
    let mut names = Vec::new();
    let mut starts = Vec::with_capacity(n as usize + 1);
    let (mut parent, mut size, mut modified, mut flags) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for id in 0..n {
        starts.push(names.len() as u32);
        names.extend_from_slice(ix.name(id).as_bytes());
        parent.push(ix.parent(id).unwrap_or(u32::MAX));
        size.push(ix.size(id));
        modified.push(
            ix.modified(id)
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(i64::MIN, |d| d.as_secs() as i64),
        );
        flags.push(u8::from(ix.is_dir(id)));
    }
    starts.push(names.len() as u32);
    let mut f = std::io::BufWriter::new(std::fs::File::create(to)?);
    f.write_all(b"MDIX0001")?;
    f.write_all(&n.to_le_bytes())?;
    for v in &starts {
        f.write_all(&v.to_le_bytes())?;
    }
    f.write_all(&names)?;
    for v in &parent {
        f.write_all(&v.to_le_bytes())?;
    }
    for v in &size {
        f.write_all(&v.to_le_bytes())?;
    }
    for v in &modified {
        f.write_all(&v.to_le_bytes())?;
    }
    f.write_all(&flags)?;
    f.flush()?;
    drop(f);
    Ok(std::fs::metadata(to)?.len())
}

fn main() {
    let copies: usize = std::env::var("S5_COPIES").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let limit = std::env::var("S5_ITEMS").ok().map(|v| v.parse::<usize>().expect("S5_ITEMS must be a number"));
    assert!(limit.is_none_or(|n| n > 1));
    let roots: Vec<PathBuf> = {
        let a: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
        if a.is_empty() { vec![PathBuf::from("/")] } else { a }
    };
    println!("# S5 portable half: Sprawl's CompactIndex (a1a3655) on {}", std::env::consts::OS);
    println!("threads available: {}", std::thread::available_parallelism().map_or(1, |n| n.get()));
    for root in roots {
        let t0 = Instant::now();
        let mut tree = walk(&root);
        let walk_ms = ms(t0.elapsed());
        if let Some(limit) = limit {
            assert!(tree.nodes.len() > 1, "benchmark root is empty or unreadable");
            let copies = (limit - 1).div_ceil(tree.nodes.len());
            println!("\n({} source items, {copies} copies including any partial copy)", tree.nodes.len());
            tree = replicate(&tree, copies, limit);
        } else if copies > 1 {
            tree = replicate(&tree, copies, usize::MAX);
            println!("\n(replicated {copies} times)");
        }
        let n = tree.nodes.len();
        let names: usize = tree.nodes.iter().map(|x| x.name.len()).sum();
        let ascii = tree.nodes.iter().filter(|x| x.name.is_ascii()).count();
        println!("\n## {} ({} items, {} errors)", root.display(), n, tree.errors);
        println!("walk (single thread, warm cache): {walk_ms:.0} ms");
        println!("names: {:.2} MB, {:.1} bytes on average; {:.2}% not ASCII", names as f64 / 1e6, names as f64 / n as f64, 100.0 * (n - ascii) as f64 / n as f64);

        let before = held();
        let t0 = Instant::now();
        let ix = CompactIndex::build(&tree);
        let build_ms = ms(t0.elapsed());
        let ix_bytes = held() - before;
        drop(tree);
        println!(
            "CompactIndex::build: {build_ms:.0} ms; heap {:.2} MB = {:.1} bytes per item ({:.1} without the names); memory() says {:.2} MB",
            ix_bytes as f64 / 1e6,
            ix_bytes as f64 / n as f64,
            (ix_bytes as f64 - names as f64) / n as f64,
            ix.memory() as f64 / 1e6
        );

        let cancel = AtomicBool::new(false);
        for q in ["readme", "ext:rs", "*.so size:>1mb", "regex:^lib.*\\.a$", "\\include\\ *.h", "folder: test", "dm:thisyear ext:toml", "zzzqqq"] {
            let query = Query::parse(q);
            assert!(query.errors().is_empty(), "{q}: {:?}", query.errors());
            let mut times = Vec::new();
            let mut hits = Vec::new();
            for _ in 0..5 {
                let t0 = Instant::now();
                hits = ix.search(&query, &cancel).unwrap();
                times.push(ms(t0.elapsed()));
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let t0 = Instant::now();
            ix.sort(&mut hits, SortBy::Size, true);
            let sort_ms = ms(t0.elapsed());
            if q.starts_with('\\') {
                assert!(hits.first().is_none_or(|&h| ix.path_of(h).is_absolute()));
            }
            println!("query {q:<24} {:>7} hits, median {:>6.1} ms of 5; sort by size {:.1} ms", hits.len(), times[2], sort_ms);
        }

        let file = std::env::temp_dir().join(format!("mdfile-s5-{}.index", std::process::id()));
        let t0 = Instant::now();
        let bytes = save(&ix, &file).unwrap();
        let save_ms = ms(t0.elapsed());
        let t0 = Instant::now();
        let back = std::fs::read(&file).unwrap();
        let load_ms = ms(t0.elapsed());
        println!(
            "saved flat arrays: {:.2} MB = {:.1} bytes per item, written in {save_ms:.0} ms, read back in {load_ms:.0} ms (warm)",
            bytes as f64 / 1e6,
            bytes as f64 / n as f64
        );
        assert_eq!(back.len() as u64, bytes);
        std::fs::remove_file(&file).unwrap();
    }
}
