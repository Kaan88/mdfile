//! The adapter's calls against real entries that are easy to get wrong: links,
//! read-only files and folders, dates, alternate streams and unusual names. Symbolic
//! links need a right most accounts lack; those checks say "skipping" without it.

use super::WinFs;
use super::testing::{Root, junction, settle};
use mdfile_core::ops::{Attrs, CopyProgress, Flow, Fs, Reparse, Times};
use std::io;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY};

/// A copy nobody watches or cancels, that remembers its last report.
#[derive(Default)]
struct Quiet {
    reported: Vec<(u64, u64)>,
    lost: Vec<String>,
}

impl CopyProgress for Quiet {
    fn progress(&mut self, copied: u64, total: u64) {
        self.reported.push((copied, total));
    }
    fn lost(&mut self, what: &str) {
        self.lost.push(what.to_string());
    }
    fn flow(&mut self) -> Flow {
        Flow::Continue
    }
}

fn read_only(path: &Path) -> bool {
    std::fs::metadata(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .permissions()
        .readonly()
}

/// A folder with one file in it, and a junction to it beside it.
fn linked_folder(root: &Root) -> (PathBuf, PathBuf) {
    let target = root.path.join("target");
    std::fs::create_dir(&target).expect("the target");
    std::fs::write(target.join("keep.txt"), b"keep").expect("its file");
    settle(&target, 1_600_000_000, 0);
    let link = root.path.join("link");
    junction(&link, &target);
    (target, link)
}

fn reparse_of(fs: &mut WinFs, path: &Path) -> Option<Reparse> {
    fs.stat(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .reparse
}

#[test]
fn a_junction_is_never_acted_through() {
    let root = Root::temp("junction");
    let (target, link) = linked_folder(&root);
    let mut fs = WinFs::new();
    let before = fs.stat(&target).expect("the target");
    assert_eq!(reparse_of(&mut fs, &link), Some(Reparse::Junction));

    fs.read_dir(&link).expect_err("listing a link");
    fs.set_dir_info(
        &link,
        Times {
            created: 1_700_000_000,
            modified: 1_700_000_000,
        },
        Attrs::HIDDEN,
    )
    .expect_err("dating a link");
    fs.remove_dir_if_empty(&link).expect_err("removing a link");
    fs.hold(&link).expect_err("holding a link");
    fs.fingerprint(&link).expect_err("hashing a link");
    fs.copy_file(&link, &root.path.join("copy"), &mut Quiet::default())
        .expect_err("copying a link");

    assert!(!root.path.join("copy").exists());
    assert_eq!(reparse_of(&mut fs, &link), Some(Reparse::Junction));
    assert_eq!(fs.stat(&target).expect("the target"), before);
    assert_eq!(std::fs::read(target.join("keep.txt")).unwrap(), b"keep");
}

/// An empty target is the dangerous one: a removal that followed the link would work.
#[test]
fn removing_an_empty_folder_takes_no_junction_or_its_target() {
    let root = Root::temp("junction_empty");
    let target = root.path.join("target");
    std::fs::create_dir(&target).expect("the target");
    let link = root.path.join("link");
    junction(&link, &target);
    let mut fs = WinFs::new();
    fs.remove_dir_if_empty(&link).expect_err("removing a link");
    assert!(target.is_dir());
    assert_eq!(reparse_of(&mut fs, &link), Some(Reparse::Junction));
}

#[test]
fn renaming_a_junction_renames_the_link() {
    let root = Root::temp("junction_rename");
    let (target, link) = linked_folder(&root);
    let mut fs = WinFs::new();
    let moved = root.path.join("moved");
    fs.rename_noreplace(&link, &moved).expect("the rename");
    assert_eq!(reparse_of(&mut fs, &moved), Some(Reparse::Junction));
    assert!(fs.stat(&link).is_err(), "the old name is gone");
    assert_eq!(reparse_of(&mut fs, &target), None);
    assert_eq!(std::fs::read(moved.join("keep.txt")).unwrap(), b"keep");
}

/// Where a write would land is asked of the place a link leads to.
#[test]
fn the_final_path_and_volume_look_through_a_junction() {
    let root = Root::temp("junction_final");
    let (target, link) = linked_folder(&root);
    let mut fs = WinFs::new();
    assert_eq!(fs.final_path(&link).expect("the link"), target);
    assert_eq!(
        fs.final_path(&link.join("keep.txt")).expect("the file"),
        target.join("keep.txt")
    );
    assert_eq!(
        fs.volume(&link).expect("the link's volume").id,
        fs.volume(&target).expect("the target's volume").id
    );
    assert_eq!(
        fs.volume(&link).expect("the link's volume").id,
        fs.stat(&target)
            .expect("the target")
            .identity
            .expect("NTFS has identities")
            .volume
    );
    let missing = fs.volume(&root.path.join("missing")).expect_err("no path");
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_symbolic_link_to_a_file_is_never_acted_through() {
    /// `ERROR_PRIVILEGE_NOT_HELD`.
    const NOT_ALLOWED: i32 = 1314;
    let root = Root::temp("symlink");
    let target = root.path.join("target.txt");
    let link = root.path.join("link.txt");
    std::fs::write(&target, b"keep").expect("the target");
    match std::os::windows::fs::symlink_file(&target, &link) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(NOT_ALLOWED) => {
            eprintln!("skipping the symbolic link checks: this account may not create one");
            return;
        }
        Err(error) => panic!("creating the link: {error}"),
    }
    let mut fs = WinFs::new();
    let copy = root.path.join("copy.txt");
    fs.hold(&link).expect_err("holding a link");
    fs.fingerprint(&link).expect_err("hashing a link");
    fs.flush(&link).expect_err("flushing a link");
    fs.copy_file(&link, &copy, &mut Quiet::default())
        .expect_err("copying a link");
    assert!(!copy.exists());
    let moved = root.path.join("moved.txt");
    fs.rename_noreplace(&link, &moved).expect("the rename");
    assert_eq!(reparse_of(&mut fs, &moved), Some(Reparse::Symlink));
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    assert_eq!(reparse_of(&mut fs, &target), None);
}

#[test]
fn a_read_only_file_is_flushed_and_stays_read_only() {
    let root = Root::temp("readonly_flush");
    let file = root.path.join("locked.txt");
    std::fs::write(&file, b"content").expect("the file");
    settle(
        &file,
        1_600_000_000,
        FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN,
    );
    let mut fs = WinFs::new();
    let before = fs.stat(&file).expect("the file");
    fs.flush(&file).expect("a read-only file flushes");
    assert_eq!(fs.stat(&file).expect("the file"), before);
    assert!(read_only(&file));
}

/// Someone else has the file open against writers: the flush fails, and the attribute
/// it lifted is back.
#[test]
fn a_flush_that_fails_puts_the_read_only_attribute_back() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = Root::temp("readonly_refused");
    let file = root.path.join("locked.txt");
    std::fs::write(&file, b"content").expect("the file");
    settle(&file, 1_600_000_000, FILE_ATTRIBUTE_READONLY);
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&file)
        .expect("a reader that admits no writer");
    WinFs::new().flush(&file).expect_err("no write access");
    drop(reader);
    assert!(read_only(&file));
}

#[test]
fn read_only_files_and_folders_are_removed() {
    let root = Root::temp("readonly_remove");
    let mut fs = WinFs::new();
    let file = root.path.join("locked.txt");
    std::fs::write(&file, b"content").expect("the file");
    settle(&file, 1_600_000_000, FILE_ATTRIBUTE_READONLY);
    let hold = fs.hold(&file).expect("the hold");
    fs.remove_via(&hold).expect("the removal");
    assert!(!file.exists());

    let folder = root.path.join("locked");
    std::fs::create_dir(&folder).expect("the folder");
    std::fs::write(folder.join("child.txt"), b"child").expect("its file");
    settle(&folder, 1_600_000_000, FILE_ATTRIBUTE_READONLY);
    let error = fs
        .remove_dir_if_empty(&folder)
        .expect_err("a folder with something in it");
    assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty);
    assert!(read_only(&folder), "a refused removal changes nothing");
    std::fs::remove_file(folder.join("child.txt")).expect("the child goes");
    fs.remove_dir_if_empty(&folder).expect("the removal");
    assert!(!folder.exists());

    // A file is not a folder, empty or not.
    std::fs::write(&file, b"").expect("an empty file");
    fs.remove_dir_if_empty(&file).expect_err("a file");
    assert!(file.exists());
}

#[test]
fn folder_attributes_come_and_go_and_others_stay() {
    let root = Root::temp("folder_info");
    let folder = root.path.join("folder");
    std::fs::create_dir(&folder).expect("the folder");
    let times = Times {
        created: 1_600_000_000,
        modified: 1_600_001_000,
    };
    let mut fs = WinFs::new();
    for attrs in [Attrs::HIDDEN.union(Attrs::READONLY), Attrs::default()] {
        fs.set_dir_info(&folder, times, attrs).expect("the call");
        let info = fs.stat(&folder).expect("the folder");
        assert_eq!(info.times, times);
        assert_eq!(info.attrs.only(Attrs::KEPT_BY_FOLDERS), attrs);
        assert!(info.is_dir());
    }
}

#[test]
fn a_copy_keeps_dates_attributes_and_streams_and_counts_every_byte() {
    let root = Root::temp("copy_all");
    let source = root.path.join("source.bin");
    let copy = root.path.join("copy.bin");
    let main = vec![7u8; 3 * 1024 * 1024];
    let stream = vec![9u8; 1024 * 1024];
    std::fs::write(&source, &main).expect("the file");
    std::fs::write(root.path.join("source.bin:extra"), &stream).expect("its stream");
    settle(
        &source,
        1_500_000_000,
        FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN,
    );
    let mut fs = WinFs::new();
    let mut progress = Quiet::default();
    fs.copy_file(&source, &copy, &mut progress)
        .expect("the copy");

    let was = fs.stat(&source).expect("the source");
    let is = fs.stat(&copy).expect("the copy");
    assert_eq!(is.times, was.times);
    assert_eq!(was.times.created, 1_500_000_000);
    assert_eq!(is.attrs, was.attrs);
    assert_eq!(is.alt_stream_bytes, stream.len() as u64);
    assert_eq!(
        fs.fingerprint(&copy).expect("the copy"),
        fs.fingerprint(&source).expect("the source")
    );

    let all = (main.len() + stream.len()) as u64;
    assert_eq!(progress.reported.last(), Some(&(all, all)));
    assert!(
        progress
            .reported
            .windows(2)
            .all(|pair| pair[0].0 <= pair[1].0),
        "the count never starts over: {:?}",
        progress.reported
    );
}

/// There is no content to report progress about, and the dates arrive all the same.
#[test]
fn an_empty_file_keeps_its_dates_and_attributes() {
    let root = Root::temp("copy_empty");
    let source = root.path.join("empty.txt");
    let copy = root.path.join("copy.txt");
    std::fs::write(&source, b"").expect("the file");
    settle(&source, 1_500_000_000, FILE_ATTRIBUTE_HIDDEN);
    let mut fs = WinFs::new();
    let mut progress = Quiet::default();
    fs.copy_file(&source, &copy, &mut progress)
        .expect("the copy");
    assert!(progress.lost.is_empty(), "{:?}", progress.lost);
    let was = fs.stat(&source).expect("the source");
    let is = fs.stat(&copy).expect("the copy");
    assert_eq!((is.size, is.times, is.attrs), (0, was.times, was.attrs));
    assert_ne!(is.identity, was.identity);
}

/// A player or an old program reads the file and does not let it be deleted. It can still
/// be held against changes, which is all a copy needs while its source goes.
#[test]
fn a_reader_that_forbids_deletion_does_not_stop_a_hold_to_read() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = Root::temp("reader");
    let file = root.path.join("song.txt");
    std::fs::write(&file, b"content").expect("the file");
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
        .open(&file)
        .expect("a reader");
    let mut fs = WinFs::new();
    fs.hold(&file).expect_err("it could not be deleted");
    let hold = fs.hold_to_read(&file).expect("it can be held");
    std::fs::write(&file, b"other").expect_err("held");
    fs.release_hold(hold);
    drop(reader);
    let hold = fs.hold(&file).expect("the reader is gone");
    fs.release_hold(hold);
}

/// Streams are hashed whatever they are called, in an order of their own.
#[test]
fn a_fingerprint_does_not_depend_on_the_order_streams_were_made_in() {
    let root = Root::temp("stream_order");
    for (file, names) in [("a.txt", ["one", "two"]), ("b.txt", ["two", "one"])] {
        std::fs::write(root.path.join(file), b"same").expect("the file");
        for name in names {
            std::fs::write(root.path.join(format!("{file}:{name}")), name).expect("a stream");
        }
    }
    let mut fs = WinFs::new();
    let a = fs.fingerprint(&root.path.join("a.txt")).expect("a");
    let b = fs.fingerprint(&root.path.join("b.txt")).expect("b");
    assert_eq!(a, b);
    std::fs::write(root.path.join("b.txt:two"), b"2wo").expect("a stream");
    assert_ne!(a, fs.fingerprint(&root.path.join("b.txt")).expect("b"));
}

#[test]
fn paths_past_260_characters_work() {
    let root = Root::temp("long");
    let mut fs = WinFs::new();
    let mut folder = root.path.clone();
    for letter in ["a", "b", "c"] {
        folder.push(letter.repeat(120));
        fs.create_dir(&folder).expect("a deep folder");
    }
    let file = folder.join("file.txt");
    assert!(file.as_os_str().len() > 260);
    std::fs::write(&file, b"deep").expect("the file");
    let copy = folder.join("copy.txt");
    fs.copy_file(&file, &copy, &mut Quiet::default())
        .expect("the copy");
    fs.flush(&copy).expect("the flush");
    assert_eq!(
        fs.fingerprint(&copy).expect("the copy"),
        fs.fingerprint(&file).expect("the file")
    );
    let renamed = folder.join("renamed.txt");
    fs.rename_noreplace(&copy, &renamed).expect("the rename");
    assert_eq!(fs.read_dir(&folder).expect("the listing").len(), 2);
    assert_eq!(fs.final_path(&renamed).expect("the path"), renamed);
    let hold = fs.hold(&renamed).expect("the hold");
    fs.remove_via(&hold).expect("the removal");
    assert!(fs.stat(&renamed).is_err());
    assert!(fs.volume(&file).is_ok());
}

/// Windows quietly turns `report.` into `report` for a program that asks plainly. The
/// two can sit side by side, and acting on one must not touch the other.
#[test]
fn a_name_ending_in_a_dot_is_its_own_file() {
    let root = Root::temp("dot");
    let plain = root.path.join("report");
    let dotted = root.path.join("report.");
    std::fs::write(&plain, b"plain").expect("the plain file");
    let verbatim = PathBuf::from(format!(r"\\?\{}", dotted.display()));
    std::fs::write(&verbatim, b"dotted").expect("the dotted file");
    let mut fs = WinFs::new();
    assert_ne!(
        fs.stat(&plain).expect("plain").identity,
        fs.stat(&dotted).expect("dotted").identity
    );
    let hold = fs.hold(&dotted).expect("the hold");
    fs.remove_via(&hold).expect("the removal");
    assert!(!verbatim.exists());
    assert_eq!(std::fs::read(&plain).expect("the plain file"), b"plain");
}

/// A stream has cached data of its own. The flush opens each one, read-only file or not,
/// and one it cannot open is a failure and not passed over.
#[test]
fn a_flush_covers_every_named_stream() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = Root::temp("stream_flush");
    let file = root.path.join("file.txt");
    let stream = root.path.join("file.txt:extra");
    std::fs::write(&file, b"content").expect("the file");
    std::fs::write(&stream, b"more").expect("its stream");
    let mut fs = WinFs::new();
    for attributes in [0, FILE_ATTRIBUTE_READONLY] {
        settle(&file, 1_600_000_000, attributes);
        let before = fs.stat(&file).expect("the file");
        fs.flush(&file).expect("the flush");
        assert_eq!(fs.stat(&file).expect("the file"), before);

        let reader = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ
            .open(&stream)
            .expect("a reader that admits no writer");
        fs.flush(&file).expect_err("the stream cannot be flushed");
        drop(reader);
        assert_eq!(fs.stat(&file).expect("the file"), before);
    }
}

/// What an interrupted copy leaves is in its source block for block, or zeros. One byte
/// of the owner's makes it theirs.
#[test]
fn an_unfinished_copy_is_told_from_one_somebody_worked_in() {
    let root = Root::temp("adds_nothing");
    let source = root.path.join("source.bin");
    let partial = root.path.join("partial.bin");
    let whole: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8 + 1).collect();
    std::fs::write(&source, &whole).expect("the source");
    std::fs::write(root.path.join("source.bin:extra"), b"stream").expect("its stream");
    let mut fs = WinFs::new();
    let mut hole = whole.clone();
    hole[65_536..131_072].fill(0);
    let mut edited = whole.clone();
    edited[150_000] ^= 1;
    let mut longer = whole.clone();
    longer.push(1);
    for (content, expected) in [
        (Vec::new(), true),
        (whole[..100_001].to_vec(), true),
        (hole, true),
        (vec![0; whole.len()], true),
        (whole.clone(), true),
        (edited, false),
        (longer, false),
    ] {
        std::fs::write(&partial, &content).expect("the partial");
        assert_eq!(
            fs.adds_nothing(&partial, &source).expect("both open"),
            expected,
            "{} bytes",
            content.len()
        );
    }
    std::fs::write(&partial, &whole).expect("the partial");
    let stream = root.path.join("partial.bin:extra");
    std::fs::write(&stream, b"str").expect("half a stream");
    assert!(fs.adds_nothing(&partial, &source).expect("both open"));
    std::fs::write(&stream, b"STR").expect("another stream");
    assert!(!fs.adds_nothing(&partial, &source).expect("both open"));
    std::fs::remove_file(&stream).expect("the stream goes");
    std::fs::write(root.path.join("partial.bin:note"), b"note").expect("a note");
    assert!(!fs.adds_nothing(&partial, &source).expect("both open"));
}

/// Half a surrogate pair is a legal name on NTFS and no Unicode text. It is listed, and
/// marked as a name no path can be built from.
#[test]
fn a_name_that_is_no_text_is_marked() {
    use std::os::windows::ffi::OsStringExt;
    let root = Root::temp("surrogate");
    let mut wide = vec![0xD83D];
    wide.extend("half.txt".encode_utf16());
    let odd = root.path.join(std::ffi::OsString::from_wide(&wide));
    std::fs::write(&odd, b"odd").expect("the file");
    std::fs::write(root.path.join("plain.txt"), b"plain").expect("the file");
    let mut entries = WinFs::new().read_dir(&root.path).expect("the listing");
    entries.sort_by_key(|entry| entry.name_is_approximate);
    let marks: Vec<bool> = entries
        .iter()
        .map(|entry| entry.name_is_approximate)
        .collect();
    assert_eq!(marks, [false, true]);
    assert_eq!(entries[0].name, "plain.txt");
}
