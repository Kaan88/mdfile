use crate::win::{invalid, wide};
use crate::{installation::Installation, private_dir::IMAGE};
use std::fmt;
use std::io;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};

pub struct Entry {
    delete: bool,
    source: String,
}

impl Entry {
    pub fn path(&self) -> &Path {
        let source = if self.delete {
            self.source.strip_prefix(r"*1\??\").unwrap_or(&self.source)
        } else {
            &self.source
        };
        Path::new(nt_path(source))
    }

    pub fn matches(&self, path: &Path) -> bool {
        self.path()
            .to_string_lossy()
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(nt_path(&path.to_string_lossy()).trim_end_matches('\\'))
    }

    pub fn deletes(&self, path: &Path) -> bool {
        self.delete && self.matches(path)
    }
}

impl fmt::Display for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}",
            if self.delete { "delete" } else { "rename" },
            self.source
        )
    }
}

pub fn for_image_directory(directory: &Path) -> io::Result<Vec<Entry>> {
    let image = directory.join(IMAGE);
    Ok(read()?
        .into_iter()
        .filter(|entry| entry.matches(directory) || entry.matches(&image))
        .collect())
}

pub fn read() -> io::Result<Vec<Entry>> {
    let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager");
    let value = wide("PendingFileRenameOperations");
    let mut bytes = 0;
    // SAFETY: live, NUL-terminated key and value and a writable byte count.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            null_mut(),
            null_mut(),
            &mut bytes,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(Vec::new());
    }
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    for _ in 0..3 {
        if bytes > 1024 * 1024 {
            return Err(invalid(
                "unexpected size of the Windows pending rename queue",
            ));
        }
        let mut buffer = vec![0u16; (bytes as usize + 4).div_ceil(2)];
        bytes = (buffer.len() * 2) as u32;
        // SAFETY: the registry API writes at most the supplied byte length.
        let code = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_MULTI_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match code {
            0 if bytes % 2 == 0 => {
                return parse_entries(&buffer[..bytes as usize / 2]);
            }
            0 => return Err(invalid("odd byte length in Windows pending rename queue")),
            ERROR_FILE_NOT_FOUND => return Ok(Vec::new()),
            ERROR_MORE_DATA => (),
            e => return Err(io::Error::from_raw_os_error(e as i32)),
        }
    }
    Err(invalid(
        "Windows pending rename queue changed while reading it",
    ))
}

fn nt_path(path: &str) -> &str {
    path.strip_prefix(r"\??\")
        .or_else(|| path.strip_prefix(r"\\?\"))
        .unwrap_or(path)
}

fn parse_entries(raw: &[u16]) -> io::Result<Vec<Entry>> {
    let mut strings = raw.split(|&c| c == 0);
    let mut entries = Vec::new();
    while let Some(source) = strings.next().filter(|s| !s.is_empty()) {
        // Consume by pairs. A blank destination is the deletion marker, not the end of the list.
        let destination = strings
            .next()
            .ok_or_else(|| invalid("incomplete Windows pending rename entry"))?;
        entries.push(Entry {
            delete: destination.is_empty(),
            source: String::from_utf16_lossy(source),
        });
    }
    Ok(entries)
}

pub fn blocking_delete<'a>(entries: &'a [Entry], install: &Installation) -> Option<&'a Entry> {
    let image = install.bin.join(IMAGE);
    entries.iter().find(|entry| {
        image
            .ancestors()
            .chain(install.data.ancestors())
            .any(|path| entry.deletes(path))
    })
}

pub fn has_ordered_deletions(entries: &[Entry], directory: &Path) -> bool {
    let image = directory.join(IMAGE);
    let mut image_queued = false;
    for entry in entries {
        if entry.deletes(&image) {
            image_queued = true;
        } else if image_queued && entry.deletes(directory) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_exact_s5_sources_and_recognizes_ordered_deletions() {
        let directory = Path::new(r"C:\Program Files\mdfile-s5-spike");
        let strings = [
            r"\??\C:\Other\s5-service.exe",
            "",
            r"\??\C:\Program Files\mdfile-s5-spike-old",
            "",
            r"\??\C:\Program Files\MDFILE-S5-SPIKE",
            "",
            r"\??\C:\Program Files\mdfile-s5-spike\s5-service.exe",
            "",
            r"\??\C:\Program Files\mdfile-s5-spike",
            r"\??\C:\elsewhere",
            r"\??\C:\Program Files\mdfile-s5-spike",
            "",
        ];
        let raw: Vec<_> = strings.into_iter().flat_map(wide).chain([0]).collect();
        let entries: Vec<_> = parse_entries(&raw)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.matches(directory) || entry.matches(&directory.join(IMAGE)))
            .collect();
        assert_eq!(entries.len(), 4);
        assert!(!has_ordered_deletions(&entries[..3], directory));
        assert!(has_ordered_deletions(&entries, directory));
    }

    #[test]
    fn reads_the_readonly_ignoring_deletion_pairs_observed_in_phase_b() {
        let directory = Path::new(r"C:\Program Files\mdfile-s5-spike");
        let image = r"*1\??\C:\Program Files\mdfile-s5-spike\s5-service.exe";
        let folder = r"*1\??\C:\Program Files\mdfile-s5-spike";
        let raw: Vec<_> = [r"*1\??\C:\Other\s5-service.exe", "", image, "", folder, ""]
            .into_iter()
            .flat_map(wide)
            .chain([0])
            .collect();
        let entries: Vec<_> = parse_entries(&raw)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.matches(directory) || entry.matches(&directory.join(IMAGE)))
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].to_string(), format!("delete {image}"));
        assert_eq!(entries[1].to_string(), format!("delete {folder}"));
        assert!(has_ordered_deletions(&entries, directory));
    }

    #[test]
    fn old_install_deletions_do_not_block_a_fresh_install_but_its_parents_can() {
        let roots = crate::installation::Roots {
            program_files: r"C:\Program Files".into(),
            program_data: r"C:\ProgramData".into(),
        };
        let old = roots.named(crate::SERVICE).unwrap();
        let new = roots
            .named("mdfile-s5-spike-0123456789abcdef0123456789abcdef")
            .unwrap();
        let mut entries = parse_entries(
            &[
                r"*1\??\C:\Program Files\mdfile-s5-spike\s5-service.exe",
                "",
                r"*1\??\C:\Program Files\mdfile-s5-spike",
                "",
            ]
            .into_iter()
            .flat_map(wide)
            .chain([0])
            .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(blocking_delete(&entries, &old).is_some());
        assert!(blocking_delete(&entries, &new).is_none());
        for path in [
            &new.bin,
            &new.data,
            &roots.program_files,
            &roots.program_data,
            &new.bin.join(IMAGE),
        ] {
            entries.push(Entry {
                delete: true,
                source: format!(r"*1\??\{}", path.display()),
            });
            assert!(
                blocking_delete(&entries, &new).is_some(),
                "{}",
                path.display()
            );
            entries.pop();
        }
    }
}
