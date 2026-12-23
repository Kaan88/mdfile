use super::*;
use crate::thumbnail::{read_listed, recheck};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    thread::sleep,
};

/// The scan bound has its own tests. Here every fixture predates the scan.
fn read_local(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    max_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> io::Result<Vec<u8>> {
    let file = Listed {
        path,
        size,
        modified,
        created,
        scanned: SystemTime::now() + Duration::from_secs(60),
    };
    read_listed(&file, max_bytes, cancelled).map(|(bytes, _)| bytes)
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        // Tests compare names, and TEMP can hold a short one (RUNNER~1).
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let root = temp.join(format!(
            "thumbnail-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn exact_native_paths_only() {
    for path in [
        r"\\server\share\a",
        r"\\?\UNC\server\share\a",
        r"\\.\C:\a",
        r"C:relative",
        r"C:\",
        r"C:\a\..",
        r"C:\.\b",
        r"C:\a\\b",
        r"C:\a:b",
        r"C:\a::$DATA",
        r"C:\a:b\c",
        r"C:\a/b",
        r"C:\*",
        "C:\\x\0y",
        r"C:\a?\b",
        r"C:\a\",
    ] {
        assert!(
            split(&path.encode_utf16().collect::<Vec<_>>()).is_err(),
            "{path}"
        );
    }
    let mut name: Vec<_> = r"\\?\c:\a.".encode_utf16().collect();
    name.push(0xd800);
    assert_eq!(split(&name).unwrap(), (67, &name[7..]));
}

#[test]
fn simulated_redirects_and_cloud_attributes_fail_closed() {
    for device in [
        r"\Device\Mup\server\share",
        r"\Device\LanmanRedirector\server",
        r"\??\C:\other",
        r"\Device\HarddiskVolume1\folder",
        r"\Device\HarddiskVolume",
    ] {
        assert!(local_device(&device.encode_utf16().collect::<Vec<_>>()).is_err());
    }
    for directory in [false, true] {
        let bits = if directory {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_ARCHIVE
        };
        assert!(attributes(bits, directory).is_ok());
        assert!(attributes(bits, !directory).is_err());
        for flag in [
            FILE_ATTRIBUTE_DEVICE,
            FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_UNPINNED,
            FILE_ATTRIBUTE_PINNED,
            FILE_ATTRIBUTE_VIRTUAL,
        ] {
            assert!(attributes(bits | flag, directory).is_err());
        }
    }
}

#[test]
fn reads_fixture_rejects_wrong_stamp_size_and_cancellation() {
    let fixture = Fixture::new();
    let path = fixture.0.join("résumé.png");
    let data = vec![73u8; 150_000];
    fs::write(&path, &data).unwrap();
    let meta = fs::metadata(&path).unwrap();
    let modified = meta.modified().ok();
    let created = meta.created().ok();
    let size = meta.len();
    let calls = Cell::new(0);
    let got = read_local(&path, size, modified, created, data.len(), || {
        calls.set(calls.get() + 1);
        false
    })
    .unwrap();
    assert_eq!(got, data);
    for (n, m, c, cap) in [
        (size, modified, created, data.len() - 1),
        (size - 1, modified, created, data.len()),
        (size, None, created, data.len()),
        (size, modified, None, data.len()),
        (size, Some(UNIX_EPOCH), created, data.len()),
        (size, modified, Some(UNIX_EPOCH), data.len()),
    ] {
        assert!(read_local(&path, n, m, c, cap, || false).is_err());
    }
    for stop in 1..=calls.get() {
        let left = Cell::new(stop);
        let err = read_local(&path, size, modified, created, data.len(), || {
            left.set(left.get() - 1);
            left.get() == 0
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
    // A program that merely has it open for writing does not hide the picture.
    let _writer = File::options().write(true).open(&path).unwrap();
    let got = read_local(&path, size, modified, created, data.len(), || false);
    assert_eq!(got.unwrap(), data);
}

/// Runs `act` at every point where a read or a recheck pauses. It must succeed
/// there, and a result may only ever be the unchanged file.
fn never_in_the_way(label: &str, act: impl Fn(&Path)) {
    let fixture = Fixture::new();
    let folder = fixture.0.join(label);
    fs::create_dir(&folder).unwrap();
    let data = vec![73u8; 2 * CHUNK + 5];
    for reading in [true, false] {
        let mut point = 1;
        loop {
            let path = folder.join(format!("{reading}-{point}.png"));
            fs::write(&path, &data).unwrap();
            let meta = fs::metadata(&path).unwrap();
            let file = Listed {
                path: &path,
                size: meta.len(),
                modified: meta.modified().ok(),
                created: meta.created().ok(),
                scanned: SystemTime::now() + Duration::from_secs(60),
            };
            let calls = Cell::new(0);
            let look = || {
                calls.set(calls.get() + 1);
                if calls.get() == point {
                    act(&path);
                }
                false
            };
            if reading {
                if let Ok((bytes, _)) = read_listed(&file, data.len(), look) {
                    assert!(bytes == data, "{label} at {point}");
                }
            } else {
                let (_, id) = read_listed(&file, data.len(), || false).unwrap();
                let _ = recheck(&file, &id, look);
            }
            if calls.get() < point {
                break;
            }
            point += 1;
        }
        assert!(point > 5);
    }
}

#[test]
fn a_read_never_blocks_a_rename() {
    never_in_the_way("rename", |path| {
        fs::rename(path, path.with_extension("moved")).unwrap();
        assert!(!path.exists());
    });
}

#[test]
fn a_read_never_blocks_a_delete_or_a_new_file_in_its_place() {
    never_in_the_way("delete", |path| {
        fs::remove_file(path).unwrap();
        fs::write(path, b"new").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new");
    });
}

#[test]
fn a_read_never_blocks_a_save_or_a_replacing_rename() {
    never_in_the_way("save", |path| {
        fs::write(path, b"saved").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"saved");
    });
    never_in_the_way("replace", |path| {
        let new = path.with_extension("tmp");
        fs::write(&new, b"atomic").unwrap();
        fs::rename(&new, path).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"atomic");
    });
}

#[test]
fn a_folder_typed_in_another_case_still_shows_its_files() {
    let fixture = Fixture::new();
    let folder = fixture.0.join("Photos");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("a.png"), b"abc").unwrap();
    let meta = fs::metadata(folder.join("a.png")).unwrap();
    let file = |path| Listed {
        path,
        size: 3,
        modified: meta.modified().ok(),
        created: meta.created().ok(),
        scanned: SystemTime::now() + Duration::from_secs(60),
    };
    let typed = fixture.0.join("pHOTOS").join("a.png");
    let (bytes, id) = read_listed(&file(&typed), 3, || false).unwrap();
    assert_eq!(bytes, b"abc");
    recheck(&file(&typed), &id, || false).unwrap();
    // The file's own name comes from the listing, so it must match exactly.
    let leaf = folder.join("A.png");
    assert!(read_listed(&file(&leaf), 3, || false).is_err());
}

#[test]
fn same_stamp_different_opened_id_is_rejected() {
    let original = Identity {
        volume: 7,
        id: [1; 16],
        bits: FILE_ATTRIBUTE_ARCHIVE,
        change: 60,
        stamp: Stamp {
            size: 3,
            modified: 50,
            created: 30,
        },
    };
    let replacement = Identity {
        id: [2; 16],
        ..original
    };
    let leaf = Some((original.stamp, original.change));
    assert!(verify_opened(original, original.volume, original.id, leaf).is_ok());
    assert!(verify_opened(replacement, original.volume, original.id, leaf).is_err());
}

fn reject_link(directory: bool) {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let fixture = Fixture::new();
    let folder = fixture.0.join("target");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("image.png");
    fs::write(&file, b"fixture").unwrap();
    let meta = fs::metadata(&file).unwrap();
    let read = |path: &Path| {
        read_local(
            path,
            meta.len(),
            meta.modified().ok(),
            meta.created().ok(),
            7,
            || false,
        )
    };
    assert_eq!(read(&file).unwrap(), b"fixture");
    let link = fixture.0.join("link");
    let created = if directory {
        symlink_dir(&folder, &link)
    } else {
        symlink_file(&file, &link)
    };
    if let Err(err) = created {
        if matches!(err.raw_os_error(), Some(1314 | 50)) {
            eprintln!("skipping symlink directory={directory}: {err}");
            return;
        }
        panic!("creating local fixture link: {err}");
    }
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    let result = if directory {
        read(&link.join("image.png"))
    } else {
        read(&link)
    };
    if directory {
        fs::remove_dir(&link).unwrap();
    } else {
        fs::remove_file(&link).unwrap();
    }
    assert!(result.is_err());
    assert_eq!(fs::read(file).unwrap(), b"fixture");
}

#[test]
fn rejects_reparse_ancestor() {
    reject_link(true);
}

#[test]
fn rejects_reparse_leaf() {
    reject_link(false);
}

#[test]
fn replacement_between_lookup_and_open_is_rejected() {
    let fixture = Fixture::new();
    let path = fixture.0.join("original");
    let other = fixture.0.join("substitute");
    fs::write(&path, b"aaa").unwrap();
    fs::write(&other, b"bbb").unwrap();
    let meta = fs::metadata(&path).unwrap();
    let wide: Vec<_> = path.as_os_str().encode_wide().collect();
    let count = split(&wide).unwrap().1.split(|&c| c == 92).count();
    let calls = Cell::new(0);
    let result = read_local(
        &path,
        3,
        meta.modified().ok(),
        meta.created().ok(),
        3,
        || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 + 2 * count {
                fs::rename(&path, fixture.0.join("old")).unwrap();
                fs::rename(&other, &path).unwrap();
            }
            false
        },
    );
    assert!(fixture.0.join("old").exists());
    assert!(result.is_err());
}

#[test]
fn changed_identity_stops_before_next_chunk_and_discards_post_read_result() {
    let before = Identity {
        volume: 2,
        id: [1; 16],
        bits: FILE_ATTRIBUTE_ARCHIVE,
        change: 50,
        stamp: Stamp {
            size: CHUNK as i64 + 1,
            modified: 40,
            created: 20,
        },
    };
    let data = vec![1; CHUNK + 1];
    for changed in [
        Identity {
            bits: FILE_ATTRIBUTE_OFFLINE,
            ..before
        },
        Identity {
            bits: FILE_ATTRIBUTE_RECALL_ON_OPEN,
            ..before
        },
        Identity {
            bits: FILE_ATTRIBUTE_REPARSE_POINT,
            ..before
        },
        Identity {
            volume: 3,
            ..before
        },
        Identity {
            id: [2; 16],
            ..before
        },
        Identity {
            change: 51,
            ..before
        },
    ] {
        for stop in [0, CHUNK, data.len()] {
            let mut input = io::Cursor::new(&data);
            let result = read_checked(&mut input, data.len(), before, &|| false, |f| {
                Ok(if f.position() == stop as u64 {
                    changed
                } else {
                    before
                })
            });
            assert!(result.is_err());
            assert_eq!(input.position(), stop as u64);
        }
    }
}

#[test]
fn background_restores_even_on_unwind() {
    std::thread::spawn(|| {
        assert_eq!(background(|| 7).unwrap(), 7);
        let panicked = std::panic::catch_unwind(|| background(|| panic!("fixture")));
        assert!(panicked.is_err());
        assert_eq!(background(|| 9).unwrap(), 9);
    })
    .join()
    .unwrap();
}

/// Past the reader's allowance for the granularity of file times.
fn settle() -> SystemTime {
    sleep(Duration::from_millis(100));
    let now = SystemTime::now();
    sleep(Duration::from_millis(100));
    now
}

fn write_dated(path: &Path, data: &[u8], date: SystemTime) {
    use std::os::windows::fs::FileTimesExt;
    fs::write(path, data).unwrap();
    let times = fs::FileTimes::new().set_modified(date).set_created(date);
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(times).unwrap();
}

#[test]
fn a_same_stamp_swap_after_the_scan_is_refused_until_the_next_scan() {
    let fixture = Fixture::new();
    let path = fixture.0.join("photo.png");
    let other = fixture.0.join("other.png");
    let date = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    write_dated(&path, b"listed", date);
    write_dated(&other, b"second", date);
    let listed = |scanned| Listed {
        path: &path,
        size: 6,
        modified: Some(date),
        created: Some(date),
        scanned,
    };
    let go = || false;
    let first = listed(settle());
    let (bytes, id) = read_listed(&first, 6, go).unwrap();
    assert_eq!(bytes, b"listed");
    recheck(&first, &id, go).unwrap();

    fs::rename(&path, fixture.0.join("old.png")).unwrap();
    fs::rename(&other, &path).unwrap();
    // A rescan could not tell the two apart.
    let meta = fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), 6);
    assert_eq!(meta.modified().unwrap(), date);
    assert_eq!(meta.created().unwrap(), date);
    assert!(read_listed(&first, 6, go).is_err());
    assert!(recheck(&first, &id, go).is_err());

    // The next scan lists the new file, so it is read as itself.
    let second = listed(settle());
    assert!(recheck(&second, &id, go).is_err());
    let (bytes, new) = read_listed(&second, 6, go).unwrap();
    assert_eq!(bytes, b"second");
    assert_ne!(new.id, id.id);
    recheck(&second, &new, go).unwrap();
}

#[test]
fn a_rewrite_with_restored_dates_is_refused_and_fails_the_recheck() {
    let fixture = Fixture::new();
    let path = fixture.0.join("photo.png");
    let date = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    write_dated(&path, b"before", date);
    let file = Listed {
        path: &path,
        size: 6,
        modified: Some(date),
        created: Some(date),
        scanned: settle(),
    };
    let (_, id) = read_listed(&file, 6, || false).unwrap();
    write_dated(&path, b"after!", date);
    assert!(recheck(&file, &id, || false).is_err());
    assert!(read_listed(&file, 6, || false).is_err());
}

#[test]
fn a_file_changed_while_the_scan_started_waits_for_the_next_one() {
    let fixture = Fixture::new();
    let path = fixture.0.join("new.png");
    fs::write(&path, b"abc").unwrap();
    let meta = fs::metadata(&path).unwrap();
    let mut file = Listed {
        path: &path,
        size: 3,
        modified: meta.modified().ok(),
        created: meta.created().ok(),
        scanned: meta.modified().unwrap(),
    };
    assert!(read_listed(&file, 3, || false).is_err());
    file.scanned = settle();
    assert_eq!(read_listed(&file, 3, || false).unwrap().0, b"abc");
}

#[test]
fn placeholders_are_exposed_at_every_step_and_the_old_mode_returns() {
    // SAFETY: both act on this test's own thread.
    let mode = || unsafe { RtlQueryThreadPlaceholderCompatibilityMode() };
    let fixture = Fixture::new();
    let path = fixture.0.join("a.png");
    fs::write(&path, b"abc").unwrap();
    let meta = fs::metadata(&path).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            // PHCM_DISGUISE_PLACEHOLDER, as Windows applies to some programs.
            assert!(unsafe { RtlSetThreadPlaceholderCompatibilityMode(1) } >= 0);
            assert_eq!(mode(), 1);
            let seen = Cell::new(0);
            let file = Listed {
                path: &path,
                size: 3,
                modified: meta.modified().ok(),
                created: meta.created().ok(),
                scanned: SystemTime::now() + Duration::from_secs(60),
            };
            let look = || {
                assert_eq!(mode(), guard::EXPOSE);
                seen.set(seen.get() + 1);
                false
            };
            let (_, id) = read_listed(&file, 3, look).unwrap();
            assert_eq!(mode(), 1);
            let reads = seen.get();
            assert!(reads > 0);
            recheck(&file, &id, look).unwrap();
            assert_eq!(mode(), 1);
            assert!(seen.get() > reads);
            assert!(read_listed(&file, 2, look).is_err());
            assert_eq!(mode(), 1);
        });
    });
}
