//! Folder generator for S8: `s8-gen <dir> <count>`. A flat folder of `count` entries with a
//! realistic name mix: zero-size files (about 94%), sub-folders (about 5%), a few hidden (dot)
//! files. Deterministic: the same count gives the same names.
//!
//! The entries are made in `<dir>.partial` and the folder is renamed to `<dir>` only once every
//! entry exists and a fresh listing counts exactly `count`, so an interrupted run never leaves a
//! folder that looks finished. A marked partial resumes after validating each existing entry.
//! An unmarked partial can be adopted only when its entire fixture is already complete.
//! Exit code 0 only on success.

use std::fs::{self, File, Metadata, OpenOptions};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MARKER_NAME: &str = ".mdfile-s8-generated-partial";
const MARKER_CONTENT: &[u8] = b"mdfile s8-gen partial directory v1\n";

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const EXT: &[&str] = &[
    "txt", "md", "jpg", "jpg", "jpg", "png", "png", "pdf", "pdf", "docx", "xlsx", "pptx", "rs",
    "toml", "json", "zip", "mp3", "mp4", "mkv", "log", "csv", "html", "exe", "dll", "ini", "cs",
    "py", "svg", "webp", "heic", "7z", "iso", "bak", "tmp",
];
const WORDS: &[&str] = &[
    "report", "invoice", "notes", "meeting", "budget", "holiday", "photo", "scan", "draft",
    "final", "backup", "project", "design", "readme", "config", "data", "export", "summary",
    "letter", "contract", "receipt", "plan", "todo", "archive", "slides", "résumé", "Übersicht",
    "写真", "отчёт", "bilder", "kopya", "özet", "çalışma",
];

fn name(i: usize, r: &mut Rng) -> String {
    let ext = EXT[r.below(EXT.len())];
    let w = WORDS[r.below(WORDS.len())];
    // The index `i` is in every pattern, so every name is unique.
    match r.below(5) {
        0 => format!("IMG_{i:05}.{ext}"),
        1 => format!("{w} {i}.{ext}"),
        2 => format!("{w}_{}-{:02}_{i}.{ext}", 2015 + r.below(11), 1 + r.below(12)),
        3 => format!("{w} {} final ({i}).{ext}", WORDS[r.below(WORDS.len())]),
        _ => format!(
            "{w}-{}-{}-{i}.{ext}",
            WORDS[r.below(WORDS.len())],
            WORDS[r.below(WORDS.len())]
        ),
    }
}

fn fail(msg: String) -> ! {
    eprintln!("s8-gen: {msg}");
    std::process::exit(1);
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

fn prepare(dir: &Path) -> io::Result<(PathBuf, PathBuf, File)> {
    let name = dir.file_name().ok_or_else(|| io::Error::other("expected a fixture directory name"))?;
    let parent = dir.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let parent = fs::canonicalize(parent)?;
    let dir = parent.join(name);
    let sibling = |suffix: &str| {
        let mut name = name.to_os_string();
        name.push(suffix);
        parent.join(name)
    };

    // Keep the same sidecar across runs so concurrent generators lock the same file.
    let lock_path = sibling(".s8-gen.lock");
    if fs::symlink_metadata(&lock_path).is_ok_and(|m| !m.is_file() || is_link(&m)) {
        return Err(io::Error::other("fixture lock is not a regular file"));
    }
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path)?;
    lock.try_lock().map_err(|e| io::Error::other(format!("cannot lock fixture: {e}")))?;

    match fs::symlink_metadata(&dir) {
        Ok(_) => return Err(io::Error::other(format!("{} exists already", dir.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let partial = sibling(".partial");
    match fs::symlink_metadata(&partial) {
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) && fs::canonicalize(&partial)? == partial => {}
        Ok(_) => return Err(io::Error::other(format!("unsafe partial directory {}", partial.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&partial)?;
            File::create_new(partial.join(MARKER_NAME))?.write_all(MARKER_CONTENT)?;
        }
        Err(e) => return Err(e),
    }
    Ok((dir, partial, lock))
}

fn fixture_entries(count: usize) -> Vec<(String, bool)> {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ count as u64);
    (0..count)
        .map(|i| {
            let k = r.below(100);
            let mut name = name(i, &mut r);
            let folder = k < 5;
            if folder {
                if let Some(dot) = name.rfind('.') {
                    name.truncate(dot);
                }
            } else if k >= 99 {
                name.insert(0, '.');
            }
            (name, folder)
        })
        .collect()
}

fn inspect_partial(partial: &Path, entries: &[(String, bool)]) -> io::Result<(Vec<bool>, bool)> {
    let expected: HashMap<_, _> = entries.iter().enumerate()
        .map(|(index, (name, folder))| (OsStr::new(name), (index, *folder)))
        .collect();
    let mut present = vec![false; entries.len()];
    let mut marked = false;
    for entry in fs::read_dir(partial)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        let unexpected = || io::Error::other(format!("unexpected entry in partial: {}", path.display()));
        if is_link(&metadata) {
            return Err(unexpected());
        }
        let name = entry.file_name();
        if name == MARKER_NAME {
            if !metadata.is_file()
                || metadata.len() != MARKER_CONTENT.len() as u64
                || fs::read(&path)? != MARKER_CONTENT
            {
                return Err(unexpected());
            }
            marked = true;
            continue;
        }
        let &(index, folder) = expected.get(name.as_os_str()).ok_or_else(unexpected)?;
        let valid = if folder {
            metadata.is_dir() && fs::read_dir(&path)?.next().transpose()?.is_none()
        } else {
            metadata.is_file() && metadata.len() == 0
        };
        if !valid {
            return Err(unexpected());
        }
        present[index] = true;
    }
    if !marked && present.contains(&false) {
        return Err(io::Error::other(format!(
            "unmarked partial {} does not contain the exact complete fixture", partial.display()
        )));
    }
    Ok((present, marked))
}

fn generate(dir: &Path, count: usize) -> io::Result<PathBuf> {
    let (dir, partial, _lock) = prepare(dir)?;
    let entries = fixture_entries(count);
    let (present, _) = inspect_partial(&partial, &entries)?;
    for ((name, folder), exists) in entries.iter().zip(present) {
        if !exists {
            let path = partial.join(name);
            if *folder { fs::create_dir(path)?; } else { File::create_new(path)?; }
        }
    }
    let (present, marked) = inspect_partial(&partial, &entries)?;
    if present.contains(&false) {
        return Err(io::Error::other(format!("fixture {} is incomplete", partial.display())));
    }
    if marked {
        fs::remove_file(partial.join(MARKER_NAME))?;
    }
    fs::rename(partial, &dir)?;
    Ok(dir)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let count = |s: String| s.parse::<usize>().ok().filter(|&n| n > 0);
    let (Some(dir), Some(count)) = (args.next(), args.next().and_then(count)) else {
        eprintln!("usage: s8-gen <dir> <count>");
        std::process::exit(2);
    };
    let dir = generate(Path::new(&dir), count).unwrap_or_else(|e| fail(format!("{dir}: {e}")));
    println!("{}: {count} entries", dir.display());
}
