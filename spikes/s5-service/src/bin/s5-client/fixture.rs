use s5_service::win::{
    Handle, delete_handle, information, invalid, link_child, open_child, rename_child, wide,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
};
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::*;

const DIRECTORY_ACCESS: u32 =
    FILE_LIST_DIRECTORY | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY | FILE_READ_ATTRIBUTES | DELETE;
const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileId {
    volume: u32,
    high: u32,
    low: u32,
}

fn identity(handle: &Handle, directory: bool) -> io::Result<FileId> {
    let info = information(handle.0)?;
    let kind = info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT);
    if kind
        != if directory {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            0
        }
    {
        return Err(invalid(
            "fixture entry is a reparse point or has the wrong type",
        ));
    }
    Ok(FileId {
        volume: info.dwVolumeSerialNumber,
        high: info.nFileIndexHigh,
        low: info.nFileIndexLow,
    })
}

fn verify(handle: &Handle, expected: FileId, directory: bool) -> io::Result<()> {
    if identity(handle, directory)? != expected {
        return Err(invalid("fixture entry has a different file ID"));
    }
    Ok(())
}

// Each key is a literal name in the root (false) or its single fixture subdirectory (true).
type Entry = (bool, String);

pub(super) struct Fixture {
    pub root: PathBuf,
    pub prefix: String,
    root_id: FileId,
    other_id: Option<FileId>,
    files: BTreeMap<Entry, FileId>,
}

impl Fixture {
    pub fn new() -> io::Result<Self> {
        let ticks = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let prefix = format!("s5-test-{}-{ticks:x}", std::process::id());
        let temp = fs::canonicalize(std::env::temp_dir())?;
        let parent = open_directory(
            &temp,
            FILE_ADD_SUBDIRECTORY | FILE_READ_ATTRIBUTES,
            SHARE | FILE_SHARE_DELETE,
        )?;
        identity(&parent, true)?;
        let root_path = temp.join(&prefix);
        // FILE_CREATE returns the identity of the new directory, without re-opening by path.
        let root = open_child(
            &parent,
            &prefix,
            DIRECTORY_ACCESS,
            SHARE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
        )?;
        let root_id = record_identity(&root, &root_path, true)?;
        let mut fixture = Self {
            root: root_path,
            prefix,
            root_id,
            other_id: None,
            files: BTreeMap::new(),
        };
        let other = open_child(
            &root,
            "other",
            DIRECTORY_ACCESS,
            SHARE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
        )
        .and_then(|other| record_identity(&other, &fixture.root.join("other"), true));
        drop(root);
        fixture.other_id = Some(other?);
        Ok(fixture)
    }

    pub fn path(&self, suffix: &str) -> PathBuf {
        self.root.join(format!("{}-{suffix}.txt", self.prefix))
    }

    pub fn alias(&self, i: usize) -> PathBuf {
        self.root
            .join("other")
            .join(format!("{}-alias-{i:02}-extension-record.txt", self.prefix))
    }

    fn key(&self, path: &Path) -> io::Result<Entry> {
        let other = match path.parent() {
            Some(parent) if parent == self.root => false,
            Some(parent) if parent == self.root.join("other") => true,
            _ => return Err(invalid("path is outside the fixture directories")),
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("invalid fixture filename"))?;
        Ok((other, name.to_owned()))
    }

    fn open_root(&self) -> io::Result<Handle> {
        let root = open_directory(&self.root, DIRECTORY_ACCESS, SHARE)?;
        verify(&root, self.root_id, true)?;
        Ok(root)
    }

    fn open_other(&self, root: &Handle, needed: bool) -> io::Result<Option<Handle>> {
        if !needed {
            return Ok(None);
        }
        let id = self
            .other_id
            .ok_or_else(|| invalid("fixture subdirectory was never created"))?;
        let other = open_child(
            root,
            "other",
            DIRECTORY_ACCESS,
            SHARE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
        )?;
        verify(&other, id, true)?;
        Ok(Some(other))
    }

    pub fn write(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let key = self.key(path)?;
        let root = self.open_root()?;
        let other = self.open_other(&root, key.0)?;
        let file = open_child(
            directory(&root, &other, &key),
            &key.1,
            GENERIC_WRITE,
            0,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
        )?;
        self.files.insert(key, record_identity(&file, path, false)?);
        file.into_file().write_all(bytes)
    }

    pub fn hard_link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.move_or_link(from, to, false)
    }

    pub fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.move_or_link(from, to, true)
    }

    fn move_or_link(&mut self, from: &Path, to: &Path, rename: bool) -> io::Result<()> {
        let from = self.key(from)?;
        let to = self.key(to)?;
        let root = self.open_root()?;
        let other = self.open_other(&root, from.0 || to.0)?;
        let id = *self
            .files
            .get(&from)
            .ok_or_else(|| invalid("fixture source was never recorded"))?;
        let source = recorded_file(directory(&root, &other, &from), &from.1, id)?;
        let target = directory(&root, &other, &to);
        if rename {
            rename_child(source.0, target, &to.1, false)?;
            self.files.remove(&from);
        } else {
            link_child(&source, target, &to.1)?;
        }
        self.files.insert(to, id);
        Ok(())
    }

    pub fn remove(&mut self, path: &Path) -> io::Result<()> {
        let key = self.key(path)?;
        let root = self.open_root()?;
        let other = self.open_other(&root, key.0)?;
        let id = *self
            .files
            .get(&key)
            .ok_or_else(|| invalid("fixture file was never recorded"))?;
        delete_handle(recorded_file(directory(&root, &other, &key), &key.1, id)?.0)?;
        self.files.remove(&key);
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let root = match self.open_root() {
            Ok(root) => root,
            Err(error) => {
                println!(
                    "Leaving fixture directory {} in place: {error}",
                    self.root.display()
                );
                return;
            }
        };
        let other_path = self.root.join("other");
        let other = match self.open_other(&root, self.other_id.is_some()) {
            Ok(other) => other,
            Err(error) => {
                println!(
                    "Leaving fixture directory {} in place: {error}",
                    other_path.display()
                );
                None
            }
        };
        for ((nested, name), id) in &self.files {
            let (parent, path) = if *nested {
                let Some(other) = &other else {
                    continue;
                };
                (other, &other_path)
            } else {
                (&root, &self.root)
            };
            match recorded_file(parent, name, *id) {
                Ok(file) => {
                    if let Err(error) = delete_handle(file.0) {
                        println!(
                            "Leaving fixture entry {} in place: {error}",
                            path.join(name).display()
                        );
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => println!(
                    "Leaving fixture entry {} in place: {error}",
                    path.join(name).display()
                ),
            }
        }
        if let Some(other) = other {
            remove_empty(other, &other_path);
        }
        remove_empty(root, &self.root);
    }
}

fn open_directory(path: &Path, access: u32, share: u32) -> io::Result<Handle> {
    // SAFETY: valid path and flags opening the directory entry without following a final reparse point.
    Handle::new(unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            access,
            share,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    })
}

fn directory<'a>(root: &'a Handle, other: &'a Option<Handle>, key: &Entry) -> &'a Handle {
    if key.0 {
        other
            .as_ref()
            .expect("fixture subdirectory opened and verified")
    } else {
        root
    }
}

fn recorded_file(parent: &Handle, name: &str, id: FileId) -> io::Result<Handle> {
    let file = open_child(parent, name, DELETE, 0, FILE_OPEN, FILE_NON_DIRECTORY_FILE)?;
    verify(&file, id, false)?;
    Ok(file)
}

fn record_identity(file: &Handle, path: &Path, directory: bool) -> io::Result<FileId> {
    identity(file, directory).inspect_err(|error| {
        println!(
            "Leaving newly created fixture entry {} in place without a recorded identity: {error}",
            path.display()
        );
    })
}

fn remove_empty(dir: Handle, path: &Path) {
    if let Err(error) = delete_handle(dir.0) {
        println!(
            "Leaving fixture directory {} and its remaining contents in place: {error}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_only_recorded_links_and_names_after_renames() {
        let mut f = Fixture::new().unwrap();
        let original = f.path("original");
        let renamed = f.path("renamed");
        let alias = f.alias(0);
        let alias_removed = f.alias(1);
        let root = f.root.clone();
        let unrelated_link = root.join("untracked-alias.txt");
        let unrelated = root.join("other").join("unrelated.txt");
        f.write(&original, b"fixture").unwrap();
        f.hard_link(&original, &alias).unwrap();
        f.hard_link(&original, &alias_removed).unwrap();
        f.remove(&alias_removed).unwrap();
        f.rename(&original, &renamed).unwrap();
        fs::hard_link(&renamed, &unrelated_link).unwrap();
        fs::write(&alias_removed, b"different file at a retired name").unwrap();
        fs::write(&unrelated, b"foreign").unwrap();
        let replaced = f.path("replaced");
        let moved = root.join("untracked-original.txt");
        f.write(&replaced, b"original ID").unwrap();
        fs::rename(&replaced, &moved).unwrap();
        fs::write(&replaced, b"replacement ID").unwrap();
        drop(f);
        assert!(!renamed.exists());
        assert!(!alias.exists());
        assert_eq!(fs::read(&unrelated_link).unwrap(), b"fixture");
        assert_eq!(
            fs::read(&alias_removed).unwrap(),
            b"different file at a retired name"
        );
        assert_eq!(fs::read(&unrelated).unwrap(), b"foreign");
        assert_eq!(fs::read(&replaced).unwrap(), b"replacement ID");
        assert_eq!(fs::read(&moved).unwrap(), b"original ID");
        for path in [
            &unrelated_link,
            &alias_removed,
            &unrelated,
            &replaced,
            &moved,
        ] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(root.join("other")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn refuses_a_replaced_fixture_subdirectory() {
        let mut f = Fixture::new().unwrap();
        let root = f.root.clone();
        let original = f.path("original");
        let alias = f.alias(0);
        f.write(&original, b"fixture").unwrap();
        f.hard_link(&original, &alias).unwrap();
        let parked = root.join("parked");
        let old_alias = parked.join(alias.file_name().unwrap());
        fs::rename(root.join("other"), &parked).unwrap();
        fs::create_dir(root.join("other")).unwrap();
        // Deliberately re-use the original file ID at the original name in the new directory.
        fs::hard_link(&original, &alias).unwrap();
        drop(f);
        assert!(!original.exists());
        assert_eq!(fs::read(&alias).unwrap(), b"fixture");
        assert_eq!(fs::read(&old_alias).unwrap(), b"fixture");
        fs::remove_file(&alias).unwrap();
        fs::remove_file(&old_alias).unwrap();
        fs::remove_dir(root.join("other")).unwrap();
        fs::remove_dir(parked).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
