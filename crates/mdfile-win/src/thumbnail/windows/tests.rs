use super::*;
use crate::thumbnail::read_local;
use std::{cell::Cell, fs, path::PathBuf};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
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
    let _writer = File::options().write(true).open(&path).unwrap();
    assert!(read_local(&path, size, modified, created, data.len(), || false).is_err());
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
            eprintln!("SKIP symlink directory={directory}: {err}");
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
