//! The bytes behind `CF_HDROP` and `Preferred DropEffect`. Pure, so every platform tests it.
//! What is read here came from another program: every length and offset is checked against
//! the block it arrived in.

use mdfile_core::clipboard::Effect;
use std::{
    ffi::{OsStr, OsString},
    io,
    path::PathBuf,
};

/// Far above any real selection. A block larger than this is not looked at.
pub const MAX_BYTES: usize = 128 << 20;
pub const MAX_PATHS: usize = 1 << 20;
/// Windows' own limit on a path, in UTF-16 units.
pub const MAX_UNITS: usize = 32_767;

/// `DROPFILES`: offset of the names, a drop point, a non-client flag, and the wide flag.
const HEADER: usize = 20;

const COPY: u32 = 1;
const MOVE: u32 = 2;
const LINK: u32 = 4;

/// Explorer offers a copy as "copy or link", and a cut as "move" alone.
pub fn effect_bits(effect: Effect) -> u32 {
    match effect {
        Effect::Copy => COPY | LINK,
        Effect::Move => MOVE,
    }
}

/// Only a plain request to move is a cut. With no answer, or an unclear one, keep the source.
pub fn effect_of(block: Option<&[u8]>) -> Effect {
    let bits = block
        .and_then(|b| b.first_chunk::<4>())
        .map(|b| u32::from_le_bytes(*b));
    match bits {
        Some(bits) if bits & MOVE != 0 && bits & COPY == 0 => Effect::Move,
        _ => Effect::Copy,
    }
}

fn bad(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

pub fn encode(paths: &[PathBuf]) -> io::Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(bad("nothing to copy"));
    }
    if paths.len() > MAX_PATHS {
        return Err(bad("too many files for the clipboard"));
    }
    let mut out = Vec::with_capacity(HEADER + paths.len() * 128);
    out.extend_from_slice(&(HEADER as u32).to_le_bytes());
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&1u32.to_le_bytes());
    for path in paths {
        let units = plain(&units_of(path.as_os_str()))?;
        // Other programs drop a trailing dot or space and would act on another file.
        if units
            .split(|&u| u == SLASH)
            .any(|part| matches!(part.last(), Some(&DOT | &SPACE)))
        {
            return Err(bad(
                "a name that ends in a dot or a space cannot go on the clipboard",
            ));
        }
        if out.len() + units.len() * 2 + 4 > MAX_BYTES {
            return Err(bad("too many files for the clipboard"));
        }
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// One path that cannot be used refuses the whole list: a paste must not quietly leave
/// something out, least of all when it is a move.
pub fn decode(block: &[u8], ansi: impl Fn(&[u8]) -> Option<OsString>) -> io::Result<Vec<PathBuf>> {
    const CUT_SHORT: &str = "the file list on the clipboard is cut short";
    if block.len() > MAX_BYTES {
        return Err(bad("the file list on the clipboard is too large"));
    }
    let word = |at: usize| {
        block
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| bad(CUT_SHORT))
    };
    let (start, wide) = (word(0)? as usize, word(16)? != 0);
    if start < HEADER {
        return Err(bad("the file list on the clipboard is damaged"));
    }
    let names = block.get(start..).ok_or_else(|| bad(CUT_SHORT))?;
    let mut paths = vec![];
    let mut push = |units: &[u16]| {
        if paths.len() == MAX_PATHS {
            return Err(bad("the file list on the clipboard is too large"));
        }
        paths.push(PathBuf::from(os_string(&plain(units)?)?));
        Ok(())
    };
    if wide {
        let mut units = names
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b));
        let mut name = vec![];
        loop {
            match units.next() {
                None => return Err(bad(CUT_SHORT)),
                Some(0) if name.is_empty() => break,
                Some(0) => push(&std::mem::take(&mut name))?,
                Some(_) if name.len() == MAX_UNITS => {
                    return Err(bad("a path on the clipboard is too long"));
                }
                Some(unit) => name.push(unit),
            }
        }
    } else {
        let mut rest = names;
        loop {
            let end = rest
                .iter()
                .take(MAX_UNITS + 1)
                .position(|&b| b == 0)
                .ok_or_else(|| bad(CUT_SHORT))?;
            if end == 0 {
                break;
            }
            let name =
                ansi(&rest[..end]).ok_or_else(|| bad("a path on the clipboard is unreadable"))?;
            push(&units_of(&name))?;
            rest = &rest[end + 1..];
        }
    }
    if paths.is_empty() {
        return Err(bad("the file list on the clipboard is empty"));
    }
    Ok(paths)
}

const SLASH: u16 = b'\\' as u16;
const DOT: u16 = b'.' as u16;
const SPACE: u16 = b' ' as u16;
const COLON: u16 = b':' as u16;

fn starts(units: &[u16], text: &str) -> bool {
    units.len() >= text.len()
        && units
            .iter()
            .zip(text.bytes())
            .all(|(&u, b)| u == b as u16 || (b.is_ascii_alphabetic() && u == (b ^ 0x20) as u16))
}

/// A full path to something inside a drive or a share, without the `\\?\` form that most
/// programs do not read. Devices, streams, relative parts and whole drives are refused.
fn plain(units: &[u16]) -> io::Result<Vec<u16>> {
    const NOT_FULL: &str = "a path on the clipboard is not a full path to a file or folder";
    let mut path: Vec<u16> = if starts(units, r"\\?\UNC\") {
        let mut path = vec![SLASH, SLASH];
        path.extend_from_slice(&units[8..]);
        path
    } else if starts(units, r"\\?\") {
        units[4..].to_vec()
    } else {
        units
            .iter()
            .map(|&u| if u == b'/' as u16 { SLASH } else { u })
            .collect()
    };
    if path.len() > MAX_UNITS {
        return Err(bad("a path on the clipboard is too long"));
    }
    if path.last() == Some(&SLASH) {
        path.pop();
    }
    let drive = path.len() > 3
        && u8::try_from(path[0]).is_ok_and(|c| c.is_ascii_alphabetic())
        && path[1] == COLON
        && path[2] == SLASH;
    let (rest, roots) = if drive {
        (&path[3..], 0)
    } else if path.starts_with(&[SLASH, SLASH]) {
        (&path[2..], 2)
    } else {
        return Err(bad(NOT_FULL));
    };
    let mut parts = 0;
    for part in rest.split(|&u| u == SLASH) {
        let dots = part.iter().all(|&u| u == DOT);
        // Empty, "." and ".." are all dots; a "server" named "." or "?" is a device.
        // Nothing on a disk has these characters. A wildcard would mean every file.
        let odd = |&u: &u16| u < 32 || u8::try_from(u).is_ok_and(|c| b":*?\"<>|/".contains(&c));
        if dots || part.iter().any(odd) {
            return Err(bad(NOT_FULL));
        }
        parts += 1;
    }
    if parts <= roots {
        return Err(bad(NOT_FULL));
    }
    Ok(path)
}

#[cfg(windows)]
fn units_of(text: &OsStr) -> Vec<u16> {
    std::os::windows::ffi::OsStrExt::encode_wide(text).collect()
}

#[cfg(not(windows))]
fn units_of(text: &OsStr) -> Vec<u16> {
    text.to_string_lossy().encode_utf16().collect()
}

#[cfg(windows)]
fn os_string(units: &[u16]) -> io::Result<OsString> {
    Ok(std::os::windows::ffi::OsStringExt::from_wide(units))
}

#[cfg(not(windows))]
fn os_string(units: &[u16]) -> io::Result<OsString> {
    String::from_utf16(units)
        .map(OsString::from)
        .map_err(|_| bad("a path on the clipboard is unreadable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn no_ansi(_: &[u8]) -> Option<OsString> {
        panic!("a wide list asked for the ANSI code page")
    }

    fn block(start: u32, wide: bool, names: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(&u32::from(wide).to_le_bytes());
        out.extend_from_slice(names);
        out
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn read(names: &str) -> io::Result<Vec<PathBuf>> {
        decode(&block(20, true, &wide(names)), no_ansi)
    }

    #[test]
    fn unicode_long_and_share_paths_survive_a_round_trip() {
        let long = format!(r"C:\{}\ğüşıöç 🎈.txt", vec!["klasör"; 60].join(r"\"));
        assert!(long.len() > 260);
        let list = paths(&[&long, r"\\nas\share\Photos", r"D:\a.b"]);
        assert_eq!(decode(&encode(&list).unwrap(), no_ansi).unwrap(), list);
    }

    #[test]
    fn the_layout_is_the_one_windows_documents() {
        let block = encode(&paths(&[r"C:\a"])).unwrap();
        assert_eq!(&block[..4], &[20, 0, 0, 0]);
        assert_eq!(&block[4..16], &[0; 12]);
        assert_eq!(&block[16..20], &[1, 0, 0, 0]);
        assert_eq!(&block[20..], wide("C:\\a\0\0"));
    }

    #[test]
    fn verbatim_paths_are_written_and_read_plainly() {
        let list = paths(&[r"\\?\C:\a\b", r"\\?\UNC\nas\share\b"]);
        let plain = paths(&[r"C:\a\b", r"\\nas\share\b"]);
        assert_eq!(decode(&encode(&list).unwrap(), no_ansi).unwrap(), plain);
        assert_eq!(
            read("\\\\?\\C:\\a\\b\0\\\\?\\UNC\\nas\\share\\b\0\0").unwrap(),
            plain
        );
        assert_eq!(
            read("C:/a/b\0C:\\a\\\0\0").unwrap(),
            paths(&[r"C:\a\b", r"C:\a"])
        );
    }

    #[test]
    fn a_path_that_names_no_file_or_folder_refuses_the_whole_list() {
        for bad in [
            "notes.txt",
            r"\a",
            "C:a",
            r"C:\",
            r"C:\a\..\b",
            r"C:\.\b",
            r"C:\a\\b",
            r"C:\a.txt:stream",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\x",
            r"\\?\GLOBALROOT\Device\x",
            r"\\nas",
            r"\\nas\share",
            "C:\\a\nb",
            r"C:\a\*",
            r"\\?\C:\a/b",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ] {
            assert!(read(&format!("C:\\good\0{bad}\0\0")).is_err(), "{bad:?}");
            assert!(encode(&paths(&[r"C:\good", bad])).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_name_other_programs_would_misread_is_not_written() {
        assert!(encode(&paths(&[r"C:\a\report."])).is_err());
        assert!(encode(&paths(&[r"C:\a \report"])).is_err());
        assert!(encode(&[]).is_err());
    }

    #[test]
    fn damaged_blocks_are_refused_at_every_length() {
        let whole = encode(&paths(&[r"C:\a", r"C:\b"])).unwrap();
        for end in 0..whole.len() {
            assert!(decode(&whole[..end], no_ansi).is_err(), "cut at {end}");
        }
        let mut padded = whole.clone();
        padded.extend_from_slice(&[7; 40]);
        assert_eq!(decode(&padded, no_ansi).unwrap().len(), 2);
        for start in [0, 19, 1_000, u32::MAX] {
            assert!(decode(&block(start, true, &wide("C:\\a\0\0")), no_ansi).is_err());
        }
        assert!(read("\0").is_err(), "an empty list");
        let endless = format!("C:\\{}\0\0", "a".repeat(MAX_UNITS));
        assert!(read(&endless).is_err());
    }

    #[test]
    fn an_offset_past_the_header_is_followed() {
        let mut names = vec![9; 6];
        names.extend(wide("C:\\a\0\0"));
        assert_eq!(
            decode(&block(26, true, &names), no_ansi).unwrap(),
            paths(&[r"C:\a"])
        );
    }

    #[test]
    fn an_older_program_can_send_ansi_names() {
        let ansi = |bytes: &[u8]| Some(OsString::from(String::from_utf8(bytes.to_vec()).ok()?));
        let list = decode(&block(20, false, b"C:\\a\0D:\\b\0\0"), ansi).unwrap();
        assert_eq!(list, paths(&[r"C:\a", r"D:\b"]));
        assert!(decode(&block(20, false, b"C:\\a\0D:\\b"), ansi).is_err());
        assert!(decode(&block(20, false, b"C:\\\xff\0\0"), ansi).is_err());
    }

    #[test]
    fn only_a_plain_move_counts_as_a_cut() {
        for effect in [Effect::Copy, Effect::Move] {
            let bits = effect_bits(effect).to_le_bytes();
            assert_eq!(effect_of(Some(&bits)), effect);
        }
        assert_eq!(effect_of(Some(&3u32.to_le_bytes())), Effect::Copy);
        assert_eq!(effect_of(Some(&[2, 0])), Effect::Copy);
        assert_eq!(effect_of(Some(&[2, 0, 0, 0, 9, 9])), Effect::Move);
        assert_eq!(effect_of(None), Effect::Copy);
    }
}
