use super::*;
use crate::listing::{Column, CompactView, Sort};
use mdshared_app::dirlist::{Attributes, Entry, ReparseKind};
use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf};

fn test_root(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"C:\{name}"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/{name}"))
    }
}

fn other_test_root(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"D:\{name}"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/other/{name}"))
    }
}

fn fs_root() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(r"C:\")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/")
    }
}

fn with_trailing_sep(path: &Path) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(MAIN_SEPARATOR_STR);
    PathBuf::from(raw)
}

fn default_view() -> CompactView {
    CompactView {
        sort: Sort {
            column: Column::Name,
            descending: false,
        },
        show_hidden: false,
        filter: String::new(),
    }
}

fn make_entry(dir: &Path, name: &str, kind: Kind, size: u64, hidden: bool) -> Entry {
    Entry {
        path: dir.join(name),
        name: name.to_owned(),
        kind,
        size,
        modified: None,
        created: None,
        hidden,
    }
}

fn folder(dir: &Path, name: &str) -> Entry {
    make_entry(dir, name, Kind::Folder, 0, false)
}

fn file(dir: &Path, name: &str, size: u64) -> Entry {
    make_entry(dir, name, Kind::File, size, false)
}

fn link(dir: &Path, name: &str) -> Entry {
    make_entry(dir, name, Kind::Other, 0, false)
}

fn snapshot(entries: Vec<Entry>, view: &CompactView) -> Snapshot {
    Snapshot::fixture(entries, view)
}

fn plain_attributes() -> Attributes {
    Attributes {
        hidden: false,
        system: false,
        read_only: false,
        offline: false,
        placeholder: false,
        reparse: ReparseKind::None,
    }
}

/// Synthetic 100k+ row source that preallocates `names` so `entry()` can return
/// borrowed `&OsStr` values, while counting every `ListingSource` call to prove
/// `Projection::new` never enumerates untouched rows.
struct SyntheticSource {
    directory: PathBuf,
    count: usize,
    folder_every: usize,
    names: Vec<OsString>,
    row_count_calls: Cell<usize>,
    entry_calls: Cell<usize>,
    row_of_calls: Cell<usize>,
}

impl SyntheticSource {
    fn new(directory: PathBuf, count: usize, folder_every: usize) -> Self {
        let names = (0..count)
            .map(|i| OsString::from(format!("item_{i:06}")))
            .collect();
        Self {
            directory,
            count,
            folder_every,
            names,
            row_count_calls: Cell::new(0),
            entry_calls: Cell::new(0),
            row_of_calls: Cell::new(0),
        }
    }

    fn reset_counts(&self) {
        self.row_count_calls.set(0);
        self.entry_calls.set(0);
        self.row_of_calls.set(0);
    }

    fn is_folder(&self, row: usize) -> bool {
        self.folder_every > 0 && row.is_multiple_of(self.folder_every)
    }
}

impl ListingSource for SyntheticSource {
    fn row_count(&self) -> usize {
        self.row_count_calls.set(self.row_count_calls.get() + 1);
        self.count
    }

    fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        self.entry_calls.set(self.entry_calls.get() + 1);
        let name = self.names.get(row)?;
        Some(CompactEntry {
            name: name.as_os_str(),
            kind: if self.is_folder(row) {
                Kind::Folder
            } else {
                Kind::File
            },
            size: row as u64,
            modified: None,
            created: None,
            attributes: plain_attributes(),
        })
    }

    fn row_of(&self, path: &Path) -> Option<usize> {
        self.row_of_calls.set(self.row_of_calls.get() + 1);
        if path.parent()? != self.directory {
            return None;
        }
        let name = path.file_name()?.to_str()?;
        let suffix = name.strip_prefix("item_")?;
        if suffix.len() != 6 {
            return None;
        }
        let row: usize = suffix.parse().ok()?;
        (row < self.count).then_some(row)
    }

    fn directory(&self) -> Option<&Path> {
        Some(&self.directory)
    }
}

/// Lossless native-name source supporting non-UTF-8 bytes (Unix) and unpaired
/// UTF-16 surrogates (Windows) without stringifying names.
struct NativeSource {
    directory: PathBuf,
    entries: Vec<(OsString, Kind)>,
}

impl NativeSource {
    fn new(directory: PathBuf, entries: Vec<(OsString, Kind)>) -> Self {
        Self { directory, entries }
    }
}

impl ListingSource for NativeSource {
    fn row_count(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        let (name, kind) = self.entries.get(row)?;
        Some(CompactEntry {
            name: name.as_os_str(),
            kind: *kind,
            size: 0,
            modified: None,
            created: None,
            attributes: plain_attributes(),
        })
    }

    fn row_of(&self, path: &Path) -> Option<usize> {
        if path.parent()? != self.directory {
            return None;
        }
        let needle = path.file_name()?;
        self.entries
            .iter()
            .position(|(name, _)| name.as_os_str() == needle)
    }

    fn directory(&self) -> Option<&Path> {
        Some(&self.directory)
    }
}

#[test]
fn collapsed_100k_root_uses_one_span_without_enumerating_rows() {
    let root = test_root("bench");
    let source = SyntheticSource::new(root.clone(), 100_000, 100);

    let projection = Projection::new(&root, &source, std::iter::empty());

    assert_eq!(projection.root(), root.as_path());
    assert_eq!(projection.len(), 100_000);
    assert!(!projection.is_empty());
    assert_eq!(projection.entry_count(), 100_000);
    assert_eq!(projection.expanded_count(), 0);
    assert_eq!(projection.span_count(), 1);
    assert_eq!(source.row_count_calls.get(), 1);
    assert_eq!(source.entry_calls.get(), 0);
    assert_eq!(source.row_of_calls.get(), 0);

    // Spot-check random rows without scanning the rest.
    for index in [0usize, 1, 50_000, 99_999] {
        let row = projection.row(index).expect("row in range");
        assert!(row.is_selectable());
        assert_eq!(row.depth(), 0);
        assert_eq!(row.directory(), root.as_path());
        match row {
            Row::Entry {
                local_row,
                expanded,
                entry,
                ..
            } => {
                assert_eq!(local_row, index);
                assert!(!expanded);
                assert_eq!(entry.name, OsStr::new(&format!("item_{index:06}")));
            }
            Row::Status { .. } => panic!("unexpected status row"),
        }
        assert_eq!(projection.parent_row(index), None);
    }
    assert!(projection.row(100_000).is_none());
    assert!(projection.path_at(100_000).is_none());
    assert!(projection.parent_row(100_000).is_none());
    assert_eq!(source.entry_calls.get(), 4);
    assert_eq!(source.row_of_calls.get(), 0);

    let target = root.join("item_075123");
    assert_eq!(projection.row_of(&target), Some(75_123));
    assert_eq!(projection.path_at(75_123), Some(target));
    assert_eq!(source.entry_calls.get(), 6);
    assert_eq!(source.row_of_calls.get(), 1);
}

#[test]
fn expanding_two_folders_in_100k_root_touches_only_candidates() {
    let root = test_root("bench");
    let source = SyntheticSource::new(root.clone(), 100_000, 100);
    let child_a_dir = root.join("item_000100");
    let child_b_dir = root.join("item_090000");
    let child_a = snapshot(
        vec![
            file(&child_a_dir, "alpha.txt", 10),
            file(&child_a_dir, "beta.txt", 20),
        ],
        &default_view(),
    );

    let projection = Projection::new(
        &root,
        &source,
        [
            (child_b_dir.as_path(), Branch::Loading),
            (child_a_dir.as_path(), Branch::Listed(&child_a)),
        ],
    );

    assert_eq!(projection.len(), 100_003);
    assert_eq!(projection.entry_count(), 100_002);
    assert_eq!(projection.expanded_count(), 2);
    // 3 root entry spans + 1 child_a entry span + 1 child_b status span
    assert_eq!(projection.span_count(), 5);
    assert_eq!(source.row_of_calls.get(), 2);
    assert_eq!(source.entry_calls.get(), 2);

    source.reset_counts();

    // Row 100 is expanded; rows 101..=102 are child_a's entries; row 103 is root local 101.
    assert!(matches!(
        projection.row(100),
        Some(Row::Entry {
            local_row: 100,
            depth: 0,
            expanded: true,
            ..
        })
    ));
    assert_eq!(projection.path_at(101), Some(child_a_dir.join("alpha.txt")));
    assert_eq!(projection.path_at(102), Some(child_a_dir.join("beta.txt")));
    assert_eq!(projection.parent_row(101), Some(100));
    assert_eq!(projection.parent_row(102), Some(100));
    assert_eq!(projection.row_of(&child_a_dir.join("beta.txt")), Some(102));

    // Root row 90_000 shifted by +2 -> 90_002; its Loading status is 90_003.
    assert_eq!(projection.row_of(&child_b_dir), Some(90_002));
    assert!(matches!(
        projection.row(90_002),
        Some(Row::Entry {
            local_row: 90_000,
            depth: 0,
            expanded: true,
            ..
        })
    ));
    assert!(matches!(
        projection.row(90_003),
        Some(Row::Status {
            directory,
            depth: 1,
            status: Status::Loading,
        }) if directory == child_b_dir
    ));
    assert_eq!(projection.path_at(90_003), None);
    assert_eq!(projection.parent_row(90_003), Some(90_002));

    // Root row 99_999 shifted by +3 -> 100_002.
    assert_eq!(projection.row_of(&root.join("item_099999")), Some(100_002));
    assert_eq!(projection.parent_row(100_002), None);
    assert!(source.entry_calls.get() < 10);
}

#[test]
fn mockup_06_depth_first_tree_and_independent_sorting() {
    let root = test_root("dev").join("mdfile");
    let crates_dir = root.join("crates");
    let core_dir = crates_dir.join("mdfile-core");
    let docs_dir = root.join("docs");
    let ref_dir = root.join("ref");

    let asc = default_view();
    let desc = CompactView {
        sort: Sort {
            column: Column::Name,
            descending: true,
        },
        show_hidden: false,
        filter: String::new(),
    };

    let root_snap = snapshot(
        vec![
            folder(&root, "crates"),
            folder(&root, "docs"),
            folder(&root, "ref"),
            file(&root, "Cargo.toml", 512),
            file(&root, "README.md", 1024),
        ],
        &asc,
    );
    // Child sorted descending while root is sorted ascending.
    let crates_snap = snapshot(
        vec![
            folder(&crates_dir, "mdfile"),
            folder(&crates_dir, "mdfile-core"),
            folder(&crates_dir, "mdfile-shell"),
        ],
        &desc,
    );
    let core_snap = snapshot(
        vec![
            folder(&core_dir, "src"),
            file(&core_dir, "Cargo.toml", 1024),
        ],
        &asc,
    );
    let docs_snap = snapshot(
        vec![
            folder(&docs_dir, "mockups"),
            folder(&docs_dir, "research"),
            file(&docs_dir, "BRIEF.md", 5 * 1024),
            file(&docs_dir, "PLAN.md", 61 * 1024),
        ],
        &asc,
    );

    let projection = Projection::new(
        &root,
        &root_snap,
        [
            (crates_dir.as_path(), Branch::Listed(&crates_snap)),
            (core_dir.as_path(), Branch::Listed(&core_snap)),
            (docs_dir.as_path(), Branch::Listed(&docs_snap)),
            (ref_dir.as_path(), Branch::Loading),
        ],
    );

    let summary: Vec<(usize, String, bool, Option<usize>)> = (0..projection.len())
        .map(|i| match projection.row(i).unwrap() {
            Row::Entry {
                entry,
                depth,
                expanded,
                ..
            } => (
                depth,
                entry.name.to_string_lossy().into_owned(),
                expanded,
                projection.parent_row(i),
            ),
            Row::Status { depth, status, .. } => (
                depth,
                format!("{status:?}"),
                false,
                projection.parent_row(i),
            ),
        })
        .collect();

    assert_eq!(
        summary,
        vec![
            (0, "crates".into(), true, None),           // 0
            (1, "mdfile-shell".into(), false, Some(0)), // 1 (crates sorted desc!)
            (1, "mdfile-core".into(), true, Some(0)),   // 2
            (2, "src".into(), false, Some(2)),          // 3 (core sorted asc!)
            (2, "Cargo.toml".into(), false, Some(2)),   // 4
            (1, "mdfile".into(), false, Some(0)),       // 5
            (0, "docs".into(), true, None),             // 6
            (1, "mockups".into(), false, Some(6)),      // 7
            (1, "research".into(), false, Some(6)),     // 8
            (1, "BRIEF.md".into(), false, Some(6)),     // 9
            (1, "PLAN.md".into(), false, Some(6)),      // 10
            (0, "ref".into(), true, None),              // 11
            (1, "Loading".into(), false, Some(11)),     // 12
            (0, "Cargo.toml".into(), false, None),      // 13
            (0, "README.md".into(), false, None),       // 14
        ]
    );

    assert_eq!(projection.len(), 15);
    assert_eq!(projection.entry_count(), 14);
    assert_eq!(projection.expanded_count(), 4);

    // Identical filenames in different folders keep distinct identities.
    assert_eq!(projection.row_of(&core_dir.join("Cargo.toml")), Some(4));
    assert_eq!(projection.row_of(&root.join("Cargo.toml")), Some(13));
    assert_eq!(projection.path_at(4), Some(core_dir.join("Cargo.toml")));
    assert_eq!(projection.path_at(13), Some(root.join("Cargo.toml")));

    // Status row is nonselectable and has no path.
    let status_row = projection.row(12).unwrap();
    assert!(!status_row.is_selectable());
    assert_eq!(status_row.directory(), ref_dir.as_path());
    assert_eq!(projection.path_at(12), None);
}

#[test]
fn failed_and_empty_branches_and_inert_descendants() {
    let root = test_root("work");
    let empty_dir = root.join("empty");
    let failed_dir = root.join("locked");
    let nested_under_failed = failed_dir.join("sub");
    let loading_dir = root.join("slow");
    let nested_under_loading = loading_dir.join("sub");

    let root_snap = snapshot(
        vec![
            folder(&root, "empty"),
            folder(&root, "locked"),
            folder(&root, "slow"),
            file(&root, "z.txt", 1),
        ],
        &default_view(),
    );
    let empty_snap = snapshot(vec![], &default_view());
    let unused_snap = snapshot(
        vec![file(&nested_under_failed, "secret.txt", 1)],
        &default_view(),
    );

    let projection = Projection::new(
        &root,
        &root_snap,
        [
            (empty_dir.as_path(), Branch::Listed(&empty_snap)),
            (failed_dir.as_path(), Branch::Failed("Access is denied.")),
            (nested_under_failed.as_path(), Branch::Listed(&unused_snap)),
            (loading_dir.as_path(), Branch::Loading),
            (nested_under_loading.as_path(), Branch::Listed(&unused_snap)),
        ],
    );

    // 0: empty (expanded, no child rows)
    // 1: locked (expanded)
    // 2: Failed("Access is denied.")
    // 3: slow (expanded)
    // 4: Loading
    // 5: z.txt
    assert_eq!(projection.len(), 6);
    assert_eq!(projection.entry_count(), 4);
    assert_eq!(projection.expanded_count(), 3);

    assert!(matches!(
        projection.row(0),
        Some(Row::Entry {
            expanded: true,
            depth: 0,
            ..
        })
    ));
    assert!(matches!(
        projection.row(2),
        Some(Row::Status {
            directory,
            depth: 1,
            status: Status::Failed("Access is denied."),
        }) if directory == failed_dir
    ));
    assert!(!projection.row(2).unwrap().is_selectable());
    assert_eq!(projection.path_at(2), None);
    assert_eq!(projection.parent_row(2), Some(1));
    assert_eq!(
        projection.row_of(&nested_under_failed.join("secret.txt")),
        None
    );
    assert_eq!(projection.row_of(&root.join("z.txt")), Some(5));
}

#[test]
fn empty_root_and_boundary_expansions() {
    let root = test_root("empty");
    let empty_snap = snapshot(vec![], &default_view());
    let proj = Projection::new(&root, &empty_snap, std::iter::empty());
    assert!(proj.is_empty());
    assert_eq!(proj.len(), 0);
    assert_eq!(proj.entry_count(), 0);
    assert_eq!(proj.expanded_count(), 0);
    assert_eq!(proj.span_count(), 0);
    assert!(proj.row(0).is_none());
    assert!(proj.path_at(0).is_none());
    assert!(proj.parent_row(0).is_none());

    // Adjacent folders at row 0 and last row (row 1).
    let dir2 = test_root("adj");
    let a = dir2.join("a");
    let b = dir2.join("b");
    let adj_snap = snapshot(
        vec![folder(&dir2, "a"), folder(&dir2, "b")],
        &default_view(),
    );
    let a_snap = snapshot(vec![file(&a, "a1", 1)], &default_view());
    let b_snap = snapshot(vec![file(&b, "b1", 2)], &default_view());

    let adj_proj = Projection::new(
        &dir2,
        &adj_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_snap)),
        ],
    );
    assert_eq!(adj_proj.len(), 4);
    assert_eq!(adj_proj.path_at(0), Some(a.clone()));
    assert_eq!(adj_proj.path_at(1), Some(a.join("a1")));
    assert_eq!(adj_proj.path_at(2), Some(b.clone()));
    assert_eq!(adj_proj.path_at(3), Some(b.join("b1")));
    assert_eq!(adj_proj.parent_row(1), Some(0));
    assert_eq!(adj_proj.parent_row(3), Some(2));
}

#[test]
fn ignores_non_folders_hidden_duplicates_and_unrelated_candidates() {
    let root = test_root("work");
    let dir_a = root.join("a");
    let dir_a_slash = with_trailing_sep(&dir_a);
    let hidden_dir = root.join("secret");
    let file_b = root.join("b.txt");
    let link_c = root.join("junction");
    let other_root = other_test_root("elsewhere").join("a");
    let system_root = fs_root();

    let root_snap = snapshot(
        vec![
            folder(&root, "a"),
            make_entry(&root, "secret", Kind::Folder, 0, true),
            file(&root, "b.txt", 10),
            link(&root, "junction"),
        ],
        &default_view(),
    );
    let a_snap = snapshot(vec![file(&dir_a, "inside.txt", 5)], &default_view());

    let proj = Projection::new(
        &root,
        &root_snap,
        [
            (dir_a.as_path(), Branch::Loading),
            (dir_a_slash.as_path(), Branch::Listed(&a_snap)), // duplicate: first wins
            (hidden_dir.as_path(), Branch::Loading),          // hidden: ignored
            (file_b.as_path(), Branch::Loading),              // file: ignored
            (link_c.as_path(), Branch::Loading),              // link/other: ignored
            (other_root.as_path(), Branch::Loading),          // unrelated: ignored
            (root.as_path(), Branch::Loading),                // root itself: ignored
            (system_root.as_path(), Branch::Loading),         // no parent: ignored
        ],
    );

    // 0: a (expanded, Loading wins over duplicate Listed)
    // 1: Loading
    // 2: b.txt
    // 3: junction
    assert_eq!(proj.len(), 4);
    assert_eq!(proj.expanded_count(), 1);
    assert!(matches!(
        proj.row(1),
        Some(Row::Status {
            status: Status::Loading,
            ..
        })
    ));
    assert_eq!(proj.row_of(&dir_a.join("inside.txt")), None);
    assert_eq!(proj.row_of(&hidden_dir), None);
    assert_eq!(proj.row_of(&file_b), Some(2));
    assert_eq!(proj.row_of(&link_c), Some(3));
}

#[test]
fn exact_native_identity_case_sensitive_and_lossless() {
    let root = test_root("native");

    #[cfg(windows)]
    let (weird_dir_name, weird_file_name) = {
        use std::os::windows::ffi::OsStringExt;
        (
            OsString::from_wide(&[b'd' as u16, 0xD800, b'r' as u16]),
            OsString::from_wide(&[b'f' as u16, 0xDC00, b'x' as u16]),
        )
    };
    #[cfg(unix)]
    let (weird_dir_name, weird_file_name) = {
        use std::os::unix::ffi::OsStringExt;
        (
            OsString::from_vec(b"d\xffr".to_vec()),
            OsString::from_vec(b"f\xfex".to_vec()),
        )
    };

    let weird_dir = root.join(&weird_dir_name);
    let weird_file = weird_dir.join(&weird_file_name);

    let root_src = NativeSource::new(
        root.clone(),
        vec![
            (OsString::from("Docs"), Kind::Folder),
            (weird_dir_name.clone(), Kind::Folder),
            (OsString::from("Readme.md"), Kind::File),
        ],
    );
    let docs_dir = root.join("Docs");
    let docs_src = NativeSource::new(
        docs_dir.clone(),
        vec![(OsString::from("Note.txt"), Kind::File)],
    );
    let weird_src = NativeSource::new(
        weird_dir.clone(),
        vec![(weird_file_name.clone(), Kind::File)],
    );

    let proj = Projection::new(
        &root,
        &root_src,
        [
            (docs_dir.as_path(), Branch::Listed(&docs_src)),
            (weird_dir.as_path(), Branch::Listed(&weird_src)),
        ],
    );

    // 0: Docs, 1: Docs/Note.txt, 2: weird_dir, 3: weird_dir/weird_file, 4: Readme.md
    assert_eq!(proj.len(), 5);
    assert_eq!(proj.path_at(2), Some(weird_dir.clone()));
    assert_eq!(proj.path_at(3), Some(weird_file.clone()));
    assert_eq!(proj.row_of(&weird_dir), Some(2));
    assert_eq!(proj.row_of(&weird_file), Some(3));
    assert_eq!(proj.parent_row(3), Some(2));

    // Exact case sensitivity on both directory and file names.
    assert_eq!(proj.row_of(&root.join("Readme.md")), Some(4));
    assert_eq!(proj.row_of(&root.join("readme.md")), None);
    assert_eq!(proj.row_of(&docs_dir.join("Note.txt")), Some(1));
    assert_eq!(proj.row_of(&docs_dir.join("note.txt")), None);
    assert_eq!(proj.row_of(&root.join("docs").join("Note.txt")), None);

    // Collapse preserves remap_anchor for lossless non-UTF-8 child.
    let collapsed = Projection::new(&root, &root_src, std::iter::empty());
    assert_eq!(collapsed.remap_row(&proj, 3), None);
    assert_eq!(collapsed.remap_anchor(&proj, 3), Some(1)); // weird_dir is now row 1
    assert_eq!(collapsed.remap_row(&proj, 4), Some(2)); // Readme.md is now row 2
}

#[test]
fn collapse_reexpand_and_selection_remap_lookup() {
    let root = test_root("tree");
    let a = root.join("a");
    let b = a.join("b");
    let c = root.join("c");

    let root_snap = snapshot(
        vec![
            folder(&root, "a"),
            folder(&root, "c"),
            file(&root, "root.txt", 10),
        ],
        &default_view(),
    );
    let a_snap = snapshot(
        vec![folder(&a, "b"), file(&a, "a.txt", 10)],
        &default_view(),
    );
    let b_snap = snapshot(
        vec![file(&b, "deep.txt", 10), file(&b, "other.txt", 10)],
        &default_view(),
    );

    let open = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_snap)),
            (c.as_path(), Branch::Loading),
        ],
    );
    // 0: a, 1: b, 2: deep.txt, 3: other.txt, 4: a.txt, 5: c, 6: Loading, 7: root.txt
    assert_eq!(open.len(), 8);

    // Collapse `a`, leaving `b` in the caller's expanded list (must remain inert).
    let collapsed_a = Projection::new(
        &root,
        &root_snap,
        [
            (b.as_path(), Branch::Listed(&b_snap)),
            (c.as_path(), Branch::Loading),
        ],
    );
    // 0: a (collapsed), 1: c (expanded), 2: Loading, 3: root.txt
    assert_eq!(collapsed_a.len(), 4);
    assert_eq!(collapsed_a.expanded_count(), 1);
    assert_eq!(collapsed_a.row_of(&b.join("deep.txt")), None);

    // Selection remap drops collapsed descendants and status rows, shifts survivors.
    let selected = [0usize, 2, 4, 5, 6, 7];
    let remapped: Vec<usize> = selected
        .into_iter()
        .filter_map(|row| collapsed_a.remap_row(&open, row))
        .collect();
    assert_eq!(remapped, vec![0, 1, 3]);

    // Anchor remap: hidden descendants at any depth map to nearest collapsed ancestor `a` (0).
    assert_eq!(collapsed_a.remap_anchor(&open, 1), Some(0)); // b -> a
    assert_eq!(collapsed_a.remap_anchor(&open, 2), Some(0)); // deep.txt -> a
    assert_eq!(collapsed_a.remap_anchor(&open, 4), Some(0)); // a.txt -> a
    // Status row `Loading` under `c` maps to its owner `c` (row 1).
    assert_eq!(collapsed_a.remap_anchor(&open, 6), Some(1));
    // Surviving entry maps to its exact new row.
    assert_eq!(collapsed_a.remap_anchor(&open, 7), Some(3));

    // Re-expanding `a` immediately brings back `b` because `b` stayed in expansion state.
    let reopened = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_snap)),
            (c.as_path(), Branch::Loading),
        ],
    );
    assert_eq!(reopened.len(), 8);
    assert_eq!(reopened.row_of(&b.join("deep.txt")), Some(2));

    // Collapsing only `b` (while `a` stays open) maps deep.txt anchor to `b`, not `a`.
    let collapsed_b = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (c.as_path(), Branch::Loading),
        ],
    );
    assert_eq!(collapsed_b.remap_row(&open, 2), None);
    assert_eq!(collapsed_b.remap_anchor(&open, 2), Some(1)); // b is row 1
    assert_eq!(collapsed_b.remap_anchor(&open, 4), Some(2)); // a.txt shifted to row 2
}

#[test]
fn remap_anchor_distinguishes_collapse_from_deletion_and_type_change() {
    let root = test_root("tree");
    let a = root.join("a");
    let b = a.join("b");

    let root_snap = snapshot(vec![folder(&root, "a")], &default_view());
    let a_snap = snapshot(
        vec![folder(&a, "b"), file(&a, "keep.txt", 1)],
        &default_view(),
    );
    let b_snap = snapshot(
        vec![file(&b, "gone.txt", 1), file(&b, "stay.txt", 1)],
        &default_view(),
    );

    let prev_listed = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_snap)),
        ],
    );
    // 0: a, 1: b, 2: gone.txt, 3: stay.txt, 4: keep.txt
    assert_eq!(prev_listed.row_of(&b.join("gone.txt")), Some(2));

    // Case 1: `gone.txt` deleted while `b` remains open -> does NOT jump to `b`.
    let b_after_delete = snapshot(vec![file(&b, "stay.txt", 1)], &default_view());
    let after_delete = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_after_delete)),
        ],
    );
    assert_eq!(after_delete.remap_row(&prev_listed, 2), None);
    assert_eq!(after_delete.remap_anchor(&prev_listed, 2), None);
    assert_eq!(after_delete.remap_anchor(&prev_listed, 3), Some(2));

    // Case 2: `b` deleted while `a` remains open -> does NOT jump to `a`.
    let a_without_b = snapshot(vec![file(&a, "keep.txt", 1)], &default_view());
    let after_b_deleted = Projection::new(
        &root,
        &root_snap,
        [(a.as_path(), Branch::Listed(&a_without_b))],
    );
    assert_eq!(after_b_deleted.remap_anchor(&prev_listed, 2), None);
    assert_eq!(after_b_deleted.remap_anchor(&prev_listed, 1), None);

    // Case 3: `b` replaced by a FILE named `b` while `a` stays open -> neither
    // a descendant nor an old status row under `b` anchors to the file `b`.
    let a_b_is_file = snapshot(
        vec![file(&a, "b", 99), file(&a, "keep.txt", 1)],
        &default_view(),
    );
    let prev_loading = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Loading),
        ],
    );
    // In prev_loading: 0: a, 1: b, 2: Loading, 3: keep.txt
    let after_b_file = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_b_is_file)),
            (b.as_path(), Branch::Loading),
        ],
    );
    assert_eq!(after_b_file.remap_anchor(&prev_listed, 2), None);
    assert_eq!(after_b_file.remap_anchor(&prev_loading, 2), None);

    // Case 4: `prev_loading` status row hidden by collapsing `a` -> maps to `a`.
    let after_collapse_a = Projection::new(&root, &root_snap, std::iter::empty());
    assert_eq!(after_collapse_a.remap_anchor(&prev_loading, 2), Some(0));

    // Case 5: cross-root projections never remap.
    let other_root = other_test_root("other");
    let other_snap = snapshot(vec![folder(&other_root, "a")], &default_view());
    let other_proj = Projection::new(&other_root, &other_snap, std::iter::empty());
    assert_eq!(other_proj.remap_row(&prev_listed, 0), None);
    assert_eq!(other_proj.remap_anchor(&prev_listed, 0), None);
}

#[test]
fn deep_nesting_and_filesystem_roots() {
    // Deep hierarchy (256 levels) runs iteratively without recursion.
    let root = test_root("deep");
    let mut dirs = vec![root.clone()];
    for i in 0..256 {
        dirs.push(dirs[i].join(format!("d{i}")));
    }
    let sources: Vec<NativeSource> = (0..256)
        .map(|i| {
            NativeSource::new(
                dirs[i].clone(),
                vec![(OsString::from(format!("d{i}")), Kind::Folder)],
            )
        })
        .collect();
    let leaf_src = NativeSource::new(
        dirs[256].clone(),
        vec![(OsString::from("leaf.bin"), Kind::File)],
    );

    let mut expanded: Vec<(&Path, Branch<'_>)> = Vec::with_capacity(256);
    for i in 1..256 {
        expanded.push((dirs[i].as_path(), Branch::Listed(&sources[i])));
    }
    expanded.push((dirs[256].as_path(), Branch::Listed(&leaf_src)));

    let proj = Projection::new(&root, &sources[0], expanded);
    assert_eq!(proj.len(), 257);
    assert_eq!(proj.expanded_count(), 256);
    assert_eq!(proj.row(256).unwrap().depth(), 256);
    assert_eq!(proj.parent_row(256), Some(255));
    assert_eq!(proj.parent_row(0), None);
    let leaf_path = dirs[256].join("leaf.bin");
    assert_eq!(proj.path_at(256), Some(leaf_path.clone()));
    assert_eq!(proj.row_of(&leaf_path), Some(256));

    // Collapse top child: leaf anchor falls back to row 0.
    let collapsed = Projection::new(&root, &sources[0], std::iter::empty());
    assert_eq!(collapsed.remap_anchor(&proj, 256), Some(0));

    // Filesystem root (`C:\` on Windows, `/` on Unix) works cleanly too.
    let top_root = fs_root();
    let sub_dir = top_root.join("system");
    let top_snap = snapshot(vec![folder(&top_root, "system")], &default_view());
    let sub_snap = snapshot(vec![file(&sub_dir, "init.bin", 42)], &default_view());
    let top_proj = Projection::new(
        &top_root,
        &top_snap,
        [(sub_dir.as_path(), Branch::Listed(&sub_snap))],
    );
    assert_eq!(top_proj.parent_row(0), None);
    assert_eq!(top_proj.parent_row(1), Some(0));
    assert_eq!(top_proj.row_of(&sub_dir.join("init.bin")), Some(1));
}

#[cfg(windows)]
#[test]
fn windows_unc_and_drive_roots() {
    let unc = PathBuf::from(r"\\server\share");
    let child = unc.join("docs");
    let unc_src = NativeSource::new(unc.clone(), vec![(OsString::from("docs"), Kind::Folder)]);
    let child_src = NativeSource::new(
        child.clone(),
        vec![(OsString::from("readme.txt"), Kind::File)],
    );

    let proj = Projection::new(
        &unc,
        &unc_src,
        [(child.as_path(), Branch::Listed(&child_src))],
    );
    assert_eq!(proj.len(), 2);
    assert_eq!(proj.parent_row(0), None);
    assert_eq!(proj.parent_row(1), Some(0));
    assert_eq!(proj.path_at(1), Some(child.join("readme.txt")));
    assert_eq!(proj.row_of(&child.join("readme.txt")), Some(1));

    let collapsed = Projection::new(&unc, &unc_src, std::iter::empty());
    assert_eq!(collapsed.remap_anchor(&proj, 1), Some(0));
}

#[test]
fn inconsistent_listing_source_cannot_return_out_of_bounds_row() {
    struct LyingSource {
        reported_len: Cell<usize>,
    }

    impl ListingSource for LyingSource {
        fn row_count(&self) -> usize {
            self.reported_len.get()
        }

        fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
            (row == 0 || row == 5).then(|| CompactEntry {
                name: OsStr::new("ghost"),
                kind: Kind::File,
                size: 0,
                modified: None,
                created: None,
                attributes: plain_attributes(),
            })
        }

        fn row_of(&self, path: &Path) -> Option<usize> {
            (path.file_name() == Some(OsStr::new("ghost"))).then_some(5)
        }
    }

    let root = test_root("lying");
    let src = LyingSource {
        reported_len: Cell::new(2),
    };
    let proj = Projection::new(&root, &src, std::iter::empty());
    assert_eq!(proj.len(), 2);
    // `row_of` returned 5, outside `0..2`: must be rejected instead of returning 5.
    assert_eq!(proj.row_of(&root.join("ghost")), None);
}

#[test]
fn resort_and_filter_remap_selection_and_anchors() {
    let root = test_root("proj");
    let docs = root.join("docs");
    let src = root.join("src");

    let asc = default_view();
    let desc = CompactView {
        sort: Sort {
            column: Column::Name,
            descending: true,
        },
        show_hidden: false,
        filter: String::new(),
    };
    let filtered = CompactView {
        sort: Sort {
            column: Column::Name,
            descending: false,
        },
        show_hidden: false,
        filter: "plan".to_owned(),
    };

    let root_entries = vec![
        folder(&root, "docs"),
        folder(&root, "src"),
        file(&root, "alpha.txt", 10),
        file(&root, "zeta.txt", 20),
    ];
    let docs_entries = vec![
        file(&docs, "BRIEF.md", 5),
        file(&docs, "PLAN.md", 60),
        file(&docs, "README.md", 2),
    ];
    let src_entries = vec![file(&src, "lib.rs", 100), file(&src, "main.rs", 50)];

    let root_asc = snapshot(root_entries.clone(), &asc);
    let docs_asc = snapshot(docs_entries.clone(), &asc);
    let src_asc = snapshot(src_entries.clone(), &asc);

    let prev = Projection::new(
        &root,
        &root_asc,
        [
            (docs.as_path(), Branch::Listed(&docs_asc)),
            (src.as_path(), Branch::Listed(&src_asc)),
        ],
    );
    // 0: docs, 1: BRIEF.md, 2: PLAN.md, 3: README.md, 4: src, 5: lib.rs, 6: main.rs, 7: alpha.txt, 8: zeta.txt
    assert_eq!(prev.row_of(&docs.join("PLAN.md")), Some(2));
    assert_eq!(prev.row_of(&src.join("main.rs")), Some(6));
    assert_eq!(prev.row_of(&root.join("alpha.txt")), Some(7));

    // Re-sort both root and docs descending while both stay expanded.
    let root_desc = snapshot(root_entries, &desc);
    let docs_desc = snapshot(docs_entries.clone(), &desc);
    let resorted = Projection::new(
        &root,
        &root_desc,
        [
            (docs.as_path(), Branch::Listed(&docs_desc)),
            (src.as_path(), Branch::Listed(&src_asc)),
        ],
    );
    // 0: src, 1: lib.rs, 2: main.rs, 3: docs, 4: README.md, 5: PLAN.md, 6: BRIEF.md, 7: zeta.txt, 8: alpha.txt
    assert_eq!(resorted.remap_row(&prev, 2), Some(5)); // PLAN.md
    assert_eq!(resorted.remap_row(&prev, 6), Some(2)); // main.rs
    assert_eq!(resorted.remap_row(&prev, 7), Some(8)); // alpha.txt
    assert_eq!(resorted.remap_anchor(&prev, 1), Some(6)); // BRIEF.md

    // Filter inside open `docs` hides BRIEF.md and README.md: they drop out of selection
    // and do NOT falsely anchor to the still-open `docs` folder.
    let docs_filtered = snapshot(docs_entries, &filtered);
    let after_filter = Projection::new(
        &root,
        &root_asc,
        [
            (docs.as_path(), Branch::Listed(&docs_filtered)),
            (src.as_path(), Branch::Listed(&src_asc)),
        ],
    );
    // 0: docs, 1: PLAN.md, 2: src, 3: lib.rs, 4: main.rs, 5: alpha.txt, 6: zeta.txt
    assert_eq!(after_filter.remap_row(&prev, 1), None); // BRIEF.md filtered out
    assert_eq!(after_filter.remap_anchor(&prev, 1), None); // still-open parent
    assert_eq!(after_filter.remap_row(&prev, 2), Some(1)); // PLAN.md survives
    assert_eq!(after_filter.remap_row(&prev, 6), Some(4)); // main.rs shifted
}

#[test]
fn remap_anchor_falls_back_when_listed_folder_becomes_loading_or_failed() {
    let root = test_root("tree");
    let a = root.join("a");
    let b = a.join("b");

    let root_snap = snapshot(
        vec![folder(&root, "a"), file(&root, "root.txt", 1)],
        &default_view(),
    );
    let a_snap = snapshot(vec![folder(&a, "b"), file(&a, "a.txt", 1)], &default_view());
    let b_snap = snapshot(vec![file(&b, "deep.txt", 1)], &default_view());

    let prev_listed = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_snap)),
        ],
    );
    // 0: a, 1: b, 2: deep.txt, 3: a.txt, 4: root.txt
    assert_eq!(prev_listed.row_of(&b.join("deep.txt")), Some(2));
    assert_eq!(prev_listed.row_of(&a.join("a.txt")), Some(3));

    // Also test a nested Status row under `b` when `a` transitions Listed -> Loading/Failed.
    let prev_nested_loading = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Loading),
        ],
    );
    // 0: a, 1: b, 2: Status::Loading(b), 3: a.txt, 4: root.txt

    for branch in [Branch::Loading, Branch::Failed("Network timeout")] {
        let next_a = Projection::new(&root, &root_snap, [(a.as_path(), branch)]);
        // 0: a (expanded: true, no live Listing), 1: Status(a), 2: root.txt
        assert_eq!(next_a.len(), 3);
        assert_eq!(next_a.remap_row(&prev_listed, 2), None);
        assert_eq!(next_a.remap_row(&prev_listed, 3), None);
        // Direct child `a/a.txt`, direct subfolder `a/b`, nested `a/b/deep.txt`,
        // and nested status row all anchor to visible folder `a` (row 0).
        assert_eq!(next_a.remap_anchor(&prev_listed, 1), Some(0));
        assert_eq!(next_a.remap_anchor(&prev_listed, 2), Some(0));
        assert_eq!(next_a.remap_anchor(&prev_listed, 3), Some(0));
        assert_eq!(next_a.remap_anchor(&prev_nested_loading, 2), Some(0));
        // Surviving root entry still maps directly.
        assert_eq!(next_a.remap_anchor(&prev_listed, 4), Some(2));

        // Transitioning only `b` (while `a` stays Listed) anchors `deep.txt` to `b` (row 1).
        let next_b = Projection::new(
            &root,
            &root_snap,
            [
                (a.as_path(), Branch::Listed(&a_snap)),
                (b.as_path(), branch),
            ],
        );
        assert_eq!(next_b.remap_anchor(&prev_listed, 2), Some(1));
        assert_eq!(next_b.remap_anchor(&prev_listed, 3), Some(3));
    }

    // Contrast: `deep.txt` removed while `b` remains Listed (now empty) -> MUST stay None.
    let b_empty = snapshot(vec![], &default_view());
    let still_listed_empty = Projection::new(
        &root,
        &root_snap,
        [
            (a.as_path(), Branch::Listed(&a_snap)),
            (b.as_path(), Branch::Listed(&b_empty)),
        ],
    );
    assert_eq!(still_listed_empty.remap_anchor(&prev_listed, 2), None);
}

#[test]
fn malformed_adapter_names_cannot_escape_or_forge_identity() {
    let root = test_root("tree");
    let sub = root.join("sub");
    let escape_target = root.join("sibling.txt");

    let mut bad_names: Vec<OsString> = vec![
        OsString::from(""),
        OsString::from("."),
        OsString::from(".."),
        OsString::from("../sibling.txt"),
        OsString::from("nested/child.txt"),
        OsString::from("trailing/"),
        OsString::from("trailing/."),
        OsString::from("./curdir"),
        OsString::from("/abs.txt"),
    ];
    #[cfg(windows)]
    {
        bad_names.extend([
            OsString::from(r"..\sibling.txt"),
            OsString::from(r"nested\child.txt"),
            OsString::from(r"trailing\"),
            OsString::from(r"\abs.txt"),
            escape_target.as_os_str().to_os_string(),
            OsString::from("C:relative.txt"),
        ]);
    }

    let root_src = NativeSource::new(
        root.clone(),
        vec![
            (OsString::from("sub"), Kind::Folder),
            (OsString::from("sibling.txt"), Kind::File),
        ],
    );
    let bad_entries: Vec<(OsString, Kind)> = bad_names
        .iter()
        .cloned()
        .map(|name| (name, Kind::File))
        .collect();
    let bad_sub_src = NativeSource::new(sub.clone(), bad_entries);

    let prev = Projection::new(
        &root,
        &root_src,
        [(sub.as_path(), Branch::Listed(&bad_sub_src))],
    );
    let collapsed = Projection::new(&root, &root_src, std::iter::empty());
    let loading = Projection::new(&root, &root_src, [(sub.as_path(), Branch::Loading)]);

    assert_eq!(prev.row_of(&escape_target), Some(1 + bad_names.len()));

    for row_idx in 1..=bad_names.len() {
        assert_eq!(
            prev.path_at(row_idx),
            None,
            "malformed name {:?} must not produce a path",
            bad_names[row_idx - 1]
        );
        assert_eq!(
            prev.remap_row(&prev, row_idx),
            None,
            "malformed name {:?} must not remap to another row",
            bad_names[row_idx - 1]
        );
        assert_eq!(
            collapsed.remap_row(&prev, row_idx),
            None,
            "malformed name {:?} must not remap on collapse",
            bad_names[row_idx - 1]
        );
        assert_eq!(
            collapsed.remap_anchor(&prev, row_idx),
            None,
            "malformed name {:?} must be rejected rather than anchored on collapse",
            bad_names[row_idx - 1]
        );
        assert_eq!(
            loading.remap_anchor(&prev, row_idx),
            None,
            "malformed name {:?} must be rejected rather than anchored on Loading",
            bad_names[row_idx - 1]
        );
    }

    // A malformed folder name in an adapter cannot be expanded or looked up either.
    struct BadFolderAdapter {
        dir: PathBuf,
        bad_name: OsString,
    }
    impl ListingSource for BadFolderAdapter {
        fn row_count(&self) -> usize {
            1
        }
        fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
            (row == 0).then(|| CompactEntry {
                name: self.bad_name.as_os_str(),
                kind: Kind::Folder,
                size: 0,
                modified: None,
                created: None,
                attributes: plain_attributes(),
            })
        }
        fn row_of(&self, path: &Path) -> Option<usize> {
            (path.parent() == Some(self.dir.as_path())).then_some(0)
        }
        fn directory(&self) -> Option<&Path> {
            Some(&self.dir)
        }
    }

    let bad_folder_src = BadFolderAdapter {
        dir: root.clone(),
        bad_name: OsString::from("evil/"),
    };
    let evil_dir = root.join("evil");
    let bad_proj = Projection::new(
        &root,
        &bad_folder_src,
        [(evil_dir.as_path(), Branch::Loading)],
    );
    assert_eq!(bad_proj.expanded_count(), 0);
    assert_eq!(bad_proj.len(), 1);
    assert_eq!(bad_proj.path_at(0), None);
    assert_eq!(bad_proj.row_of(&evil_dir), None);
}

#[test]
fn snapshot_prepared_through_projection_and_mispaired_binding() {
    use mdshared_app::dirlist::{BatchOptions, CompactEvent, CompactRead, StreamHooks};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "mdfile-treelist-prepared-{}-{id}",
        std::process::id()
    ));
    let docs = base.join("docs");
    let src = base.join("src");
    std::fs::create_dir_all(&docs).expect("create docs");
    std::fs::create_dir_all(&src).expect("create src");
    let _guard = TempDir(base.clone());
    std::fs::write(base.join("README.md"), b"readme").expect("write README.md");
    std::fs::write(docs.join("PLAN.md"), b"plan").expect("write PLAN.md");
    std::fs::write(src.join("lib.rs"), b"lib").expect("write lib.rs");

    let read_prepared = |dir: &Path, view: CompactView| -> CompactListing {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let mut read = CompactRead::start(
            dir.to_path_buf(),
            view,
            BatchOptions::new(),
            move || {
                let _ = tx.try_send(());
            },
            StreamHooks::new(),
        )
        .expect("start CompactRead");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            for event in read.take_events() {
                if let CompactEvent::Complete(_, result) = event {
                    return result.expect("CompactRead complete");
                }
            }
            let now = Instant::now();
            assert!(now < deadline, "CompactRead timed out");
            let _ = rx.recv_timeout(deadline.saturating_duration_since(now));
        }
    };

    let root_compact = read_prepared(&base, default_view());
    let docs_compact = read_prepared(&docs, default_view());
    let src_compact = read_prepared(&src, default_view());

    let root_snap = Snapshot::Prepared(root_compact);
    let docs_snap = Snapshot::Prepared(docs_compact.clone());
    let src_snap = Snapshot::Prepared(src_compact);

    // 1. Valid Snapshot::Prepared root and child projection works end-to-end.
    let valid = Projection::new(
        &base,
        &root_snap,
        [(docs.as_path(), Branch::Listed(&docs_snap))],
    );
    // 0: docs, 1: docs/PLAN.md, 2: src, 3: README.md
    assert_eq!(valid.len(), 4);
    assert_eq!(valid.expanded_count(), 1);
    assert_eq!(valid.path_at(1), Some(docs.join("PLAN.md")));
    assert_eq!(valid.row_of(&docs.join("PLAN.md")), Some(1));
    assert_eq!(valid.parent_row(1), Some(0));

    // Trailing separator on the mounted path is component-equal and still binds cleanly.
    let docs_trailing = with_trailing_sep(&docs);
    let valid_trailing = Projection::new(
        &base,
        &root_snap,
        [(docs_trailing.as_path(), Branch::Listed(&docs_compact))],
    );
    assert_eq!(valid_trailing.len(), 4);
    assert_eq!(valid_trailing.expanded_count(), 1);
    assert_eq!(valid_trailing.row_of(&docs.join("PLAN.md")), Some(1));

    // Real Snapshot::Prepared transitions Listed -> Loading -> collapsed keep anchor on `docs`.
    let docs_loading = Projection::new(&base, &root_snap, [(docs.as_path(), Branch::Loading)]);
    assert_eq!(docs_loading.remap_row(&valid, 1), None);
    assert_eq!(docs_loading.remap_anchor(&valid, 1), Some(0));
    assert_eq!(docs_loading.remap_row(&valid, 3), Some(3));

    // 2. Mispaired child: mounting `src_snap` under `docs` must be rejected, not forge `docs/lib.rs`.
    let mispaired_child = Projection::new(
        &base,
        &root_snap,
        [(docs.as_path(), Branch::Listed(&src_snap))],
    );
    assert_eq!(mispaired_child.expanded_count(), 0);
    assert_eq!(mispaired_child.len(), 3);
    assert_eq!(mispaired_child.row_of(&docs.join("lib.rs")), None);
    assert!(matches!(
        mispaired_child.row(0),
        Some(Row::Entry {
            expanded: false,
            ..
        })
    ));

    // A mispaired candidate followed by a valid candidate for the same folder does not poison it.
    let recovered = Projection::new(
        &base,
        &root_snap,
        [
            (docs.as_path(), Branch::Listed(&src_snap)),
            (docs.as_path(), Branch::Listed(&docs_snap)),
        ],
    );
    assert_eq!(recovered.expanded_count(), 1);
    assert_eq!(recovered.row_of(&docs.join("PLAN.md")), Some(1));

    // 3. Mispaired root (wrong folder or wrong case): rejected as an empty projection.
    let mispaired_root = Projection::new(&base, &docs_snap, std::iter::empty());
    assert!(mispaired_root.is_empty());
    assert_eq!(mispaired_root.len(), 0);
    assert_eq!(mispaired_root.path_at(0), None);

    let wrong_case_docs = base.join("DOCS");
    let mispaired_case_root = Projection::new(&wrong_case_docs, &docs_snap, std::iter::empty());
    assert!(mispaired_case_root.is_empty());
}

#[test]
fn root_spans_locate_the_roots_own_rows_around_open_folders() {
    let root = test_root("spans");
    let a = root.join("a");
    let view = default_view();
    let root_rows = snapshot(
        vec![folder(&root, "a"), folder(&root, "b"), file(&root, "c", 1)],
        &view,
    );
    let a_rows = snapshot(vec![file(&a, "x", 1), file(&a, "y", 1)], &view);
    let spans = |expanded: Vec<(&Path, Branch<'_>)>| {
        Projection::new(&root, &root_rows, expanded)
            .root_spans()
            .collect::<Vec<_>>()
    };
    assert_eq!(spans(vec![]), [(0, 0..3)]);
    assert_eq!(
        spans(vec![(&a, Branch::Listed(&a_rows))]),
        [(0, 0..1), (3, 1..3)]
    );
    let b = root.join("b");
    assert_eq!(
        spans(vec![(&a, Branch::Listed(&a_rows)), (&b, Branch::Loading)]),
        [(0, 0..1), (3, 1..2), (5, 2..3)]
    );
}
