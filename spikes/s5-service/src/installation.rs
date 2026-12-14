use crate::{SERVICE, private_dir::IMAGE, win::invalid};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

pub fn fresh_name(name: &str) -> bool {
    name.strip_prefix(SERVICE)
        .and_then(|suffix| suffix.strip_prefix('-'))
        .is_some_and(|hex| {
            hex.len() == 32
                && hex
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}

pub fn s5_name(name: &str) -> bool {
    name == SERVICE || fresh_name(name)
}

pub struct Roots {
    pub program_files: PathBuf,
    pub program_data: PathBuf,
}

pub struct Installation {
    pub name: String,
    pub bin: PathBuf,
    pub data: PathBuf,
}

impl Roots {
    pub fn system() -> io::Result<Self> {
        Ok(Self {
            program_files: known_folder(&FOLDERID_ProgramFiles)?,
            program_data: known_folder(&FOLDERID_ProgramData)?,
        })
    }

    pub fn named(&self, name: &str) -> io::Result<Installation> {
        if !s5_name(name) {
            return Err(invalid("invalid S5 installation name"));
        }
        Ok(Installation {
            name: name.to_owned(),
            bin: self.program_files.join(name),
            data: self.program_data.join(name),
        })
    }

    pub fn from_paths(&self, image: &Path, data: &Path) -> io::Result<Installation> {
        let name = image
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid("missing S5 image directory"))?;
        let install = self.named(name)?;
        if !same_path(image, &install.bin.join(IMAGE)) || !same_path(data, &install.data) {
            return Err(invalid("unexpected S5 image or data path"));
        }
        Ok(install)
    }

    pub fn from_command(&self, command: &str) -> io::Result<Installation> {
        // The installer quotes both paths and writes the optional memory limit after idle.
        let (image, rest) = command
            .strip_prefix('"')
            .and_then(|s| s.split_once("\" "))
            .ok_or_else(|| invalid("invalid SCM image path"))?;
        let (args, data) = rest
            .split_once(" \"")
            .and_then(|(args, path)| Some((args, path.strip_suffix('"')?)))
            .ok_or_else(|| invalid("invalid SCM data path"))?;
        let config: Vec<_> = args.split_whitespace().collect();
        let valid = match config.as_slice() {
            [_, _, _] => true,
            [_, _, _, limit] => crate::memory::LiveMemory::from_mib(limit).is_ok(),
            _ => false,
        };
        if args.contains('"') || !valid {
            return Err(invalid("invalid SCM launch arguments"));
        }
        self.from_paths(Path::new(image), Path::new(data))
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.to_str()
        .zip(right.to_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn known_folder(id: &GUID) -> io::Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: known-folder GUID and writable output pointer, with the current process token.
    let result = unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut path) };
    let value = if result >= 0 && !path.is_null() {
        let mut len = 0;
        // SAFETY: a successful SHGetKnownFolderPath gives a NUL-terminated string.
        unsafe {
            while *path.add(len) != 0 {
                len += 1;
            }
            Ok(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(path, len),
            )))
        }
    } else {
        Err(io::Error::other(format!(
            "could not resolve installation folder: {result:#x}"
        )))
    };
    unsafe { CoTaskMemFree(path.cast()) };
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_registered_paths_and_refuses_paths_outside_the_installation() {
        let roots = Roots {
            program_files: r"C:\Program Files".into(),
            program_data: r"C:\ProgramData".into(),
        };
        let name = "mdfile-s5-spike-0123456789abcdef0123456789abcdef";
        for name in [name, SERVICE] {
            let command = format!(
                r#""C:\Program Files\{name}\s5-service.exe" S-1-5-21-1 C 60 "C:\ProgramData\{name}""#
            );
            assert_eq!(roots.from_command(&command).unwrap().name, name);
            let custom = command.replace(" C 60 ", " C 60 2048 ");
            assert_eq!(roots.from_command(&custom).unwrap().name, name);
            assert!(
                roots
                    .from_command(&custom.replace(" 2048 ", " 0 "))
                    .is_err()
            );
            assert!(
                roots
                    .from_command(&command.replace("ProgramData", "Other"))
                    .is_err()
            );
            assert!(
                roots
                    .from_command(&command.replace("Program Files", "Other"))
                    .is_err()
            );
            assert!(
                roots
                    .from_command(&command.replace("s5-service.exe", "other.exe"))
                    .is_err()
            );
            assert!(roots.from_command(&format!("{command} extra")).is_err());
        }
        assert!(roots.named("mdfile-s5-spike-..").is_err());
    }
}
