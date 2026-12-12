//! Folder generator for S8: `s8-gen <dir> <count>`. A flat folder of `count` entries with a
//! realistic name mix: zero-size files (about 94%), sub-folders (about 5%), a few hidden (dot)
//! files. Deterministic: the same count gives the same names.

use std::fs;
use std::path::Path;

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

fn main() {
    let mut a = std::env::args().skip(1);
    let (Some(dir), Some(count)) = (a.next(), a.next().and_then(|c| c.parse::<usize>().ok()))
    else {
        eprintln!("usage: s8-gen <dir> <count>");
        std::process::exit(2);
    };
    let dir = Path::new(&dir);
    fs::create_dir_all(dir).expect("create dir");
    let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ count as u64);
    for i in 0..count {
        let k = r.below(100);
        let mut n = name(i, &mut r);
        if k < 5 {
            // A folder: the name without its extension.
            if let Some((stem, _)) = n.rsplit_once('.') {
                n = stem.to_string();
            }
            fs::create_dir(dir.join(&n)).expect("create folder");
        } else {
            if k >= 99 {
                n.insert(0, '.');
            }
            fs::File::create(dir.join(&n)).expect("create file");
        }
    }
    println!("{}: {count} entries", dir.display());
}
