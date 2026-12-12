//! The shim: what Sprawl's query, kinds, compact, search and filter modules use from
//! sprawl-core's lib.rs and progress.rs, copied from Kaan88/sprawl at a1a3655 with the Windows
//! parts (elevation, long-path names, scanning) left out. The five modules in `core/` are
//! Sprawl's as copied (COPIED.sha256), except one marked local-time change in `query.rs`.

#[path = "core/compact.rs"]
pub mod compact;
#[path = "core/filter.rs"]
pub mod filter;
#[path = "core/kinds.rs"]
pub mod kinds;
#[path = "core/query.rs"]
pub mod query;
#[path = "core/search.rs"]
pub mod search;

pub use filter::{filter_tree, matches, Filter};

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// `FILE_ATTRIBUTE_*` bits as found in [`Node::attributes`]. (lib.rs)
pub mod attr {
    pub const READONLY: u32 = 0x1;
    pub const HIDDEN: u32 = 0x2;
    pub const SYSTEM: u32 = 0x4;
    pub const DIRECTORY: u32 = 0x10;
    pub const ARCHIVE: u32 = 0x20;
    pub const NORMAL: u32 = 0x80;
    pub const TEMPORARY: u32 = 0x100;
    pub const SPARSE_FILE: u32 = 0x200;
    pub const REPARSE_POINT: u32 = 0x400;
    pub const COMPRESSED: u32 = 0x800;
    pub const WOF: u32 = 0x8000_0000;
    pub const WOF_UNCHECKED: u32 = 0x4000_0000;
    pub const OFFLINE: u32 = 0x1000;
    pub const NOT_CONTENT_INDEXED: u32 = 0x2000;
    pub const ENCRYPTED: u32 = 0x4000;
}

/// How a tree was produced. (progress.rs)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanMethod {
    #[default]
    Walk,
    Mft,
    Csv,
}

/// One file or folder. (lib.rs)
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub allocated: u64,
    pub files: u64,
    pub folders: u64,
    pub modified: Option<SystemTime>,
    pub attributes: u32,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub id: u64,
}

impl Node {
    pub fn items(&self) -> u64 {
        self.files + self.folders
    }
    pub fn extension(&self) -> String {
        extension_of(&self.name)
    }
    pub fn is_hidden(&self) -> bool {
        self.attributes & attr::HIDDEN != 0
    }
    pub fn is_compressed(&self) -> bool {
        self.attributes & (attr::COMPRESSED | attr::WOF) != 0
    }
    pub fn is_system(&self) -> bool {
        self.attributes & attr::SYSTEM != 0
    }
    pub fn is_reparse_point(&self) -> bool {
        self.attributes & attr::REPARSE_POINT != 0
    }
}

/// A scanned folder. Children always have higher indices than their parent. (lib.rs)
#[derive(Debug, Clone, Default)]
pub struct Tree {
    pub root_path: PathBuf,
    pub nodes: Vec<Node>,
    pub errors: u64,
    pub method: ScanMethod,
    pub volumes: Vec<(PathBuf, u64)>,
}

pub const UNKNOWN_VOLUME: u64 = 0;
pub const ROOT: usize = 0;
pub const MULTIPLE: &str = "Multiple";

fn root_parts(p: &Path) -> Vec<String> {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .filter(|c| c != "\\")
        .collect()
}

fn scanned_volume(roots: &[(PathBuf, u64)], path: &Path) -> Option<u64> {
    let want = root_parts(path);
    roots
        .iter()
        .map(|(r, v)| (root_parts(r), *v))
        .filter(|(r, _)| want.starts_with(r))
        .max_by_key(|(r, _)| r.len())
        .map(|(_, v)| v)
        .filter(|&v| v != UNKNOWN_VOLUME)
}

impl Tree {
    pub fn volume_of(&self, p: &Path) -> Option<u64> {
        scanned_volume(&self.volumes, p)
    }
}

pub fn extension_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i + 1..].to_lowercase(),
        _ => "(none)".to_string(),
    }
}

impl Tree {
    /// Sprawl's lib.rs `path_of`, copied.
    pub fn path_of(&self, index: usize) -> PathBuf {
        let mut parts = Vec::new();
        let mut i = index;
        while let Some(p) = self.nodes[i].parent {
            parts.push(self.nodes[i].name.as_str());
            i = p;
        }
        let mut path = self.root_path.clone();
        for part in parts.iter().rev() {
            path.push(part);
        }
        path
    }

    /// Folder totals, children by size: Sprawl's lib.rs `compute_totals`, copied.
    pub fn compute_totals(&mut self) {
        for n in self.nodes.iter_mut().filter(|n| n.is_dir && !n.children.is_empty()) {
            n.size = 0;
            n.allocated = 0;
            n.files = 0;
            n.folders = 0;
        }
        for i in (1..self.nodes.len()).rev() {
            let (size, allocated, files, folders, is_dir) = {
                let n = &self.nodes[i];
                (n.size, n.allocated, n.files, n.folders, n.is_dir)
            };
            if let Some(p) = self.nodes[i].parent {
                let parent = &mut self.nodes[p];
                parent.size = parent.size.saturating_add(size);
                parent.allocated = parent.allocated.saturating_add(allocated);
                parent.files = parent.files.saturating_add(files);
                parent.folders = parent.folders.saturating_add(folders + u64::from(is_dir));
            }
        }
        for i in 0..self.nodes.len() {
            if self.nodes[i].children.is_empty() {
                continue;
            }
            let mut c = std::mem::take(&mut self.nodes[i].children);
            let nodes = &self.nodes;
            c.sort_by(|a, b| nodes[*b].size.cmp(&nodes[*a].size).then_with(|| nodes[*a].name.cmp(&nodes[*b].name)));
            c.shrink_to_fit();
            self.nodes[i].children = c;
        }
    }
}
