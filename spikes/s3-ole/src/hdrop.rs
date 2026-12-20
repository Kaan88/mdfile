//! The bytes of `CF_HDROP`: a `DROPFILES` header, then the full paths as UTF-16, each ended by
//! a nul, and one more nul at the end. Built for the drag source's data object and read back
//! from a drop (the Windows code locks the `HGLOBAL` and passes the bytes here).
//!
//! Paths are `&str`: a path that is not valid Unicode (an unpaired surrogate in a Windows name)
//! cannot go through here; the spike says so rather than lose it silently (`build` refuses).

/// The header: `pFiles`, `pt.x`, `pt.y`, `fNC`, `fWide` (five 4-byte fields).
pub const HEADER: usize = 20;

/// Why a block was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// No path to carry, or one that is empty or has a nul in it.
    BadPath,
    /// Shorter than its header, or the names start outside it, or an odd byte count.
    Truncated,
    /// `fWide` is 0: the names are ANSI, which the spike does not read.
    Ansi,
    /// The last name has no nul, or the list has no ending nul.
    Unterminated,
}

/// A `CF_HDROP` block for `paths` (wide names, point 0,0, `fNC` 0).
pub fn build(paths: &[&str]) -> Result<Vec<u8>, Error> {
    if paths.is_empty() || paths.iter().any(|p| p.is_empty() || p.contains('\0')) {
        return Err(Error::BadPath);
    }
    let mut out = Vec::with_capacity(HEADER + paths.iter().map(|p| 2 * (p.len() + 1)).sum::<usize>() + 2);
    out.extend_from_slice(&(HEADER as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

/// The paths of a `CF_HDROP` block, in order. Names that are not valid UTF-16 come back with
/// U+FFFD (lossy: the spike only shows them).
pub fn parse(bytes: &[u8]) -> Result<Vec<String>, Error> {
    if bytes.len() < HEADER {
        return Err(Error::Truncated);
    }
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let start = word(0) as usize;
    if word(16) == 0 {
        return Err(Error::Ansi);
    }
    if start < HEADER || start > bytes.len() || (bytes.len() - start) % 2 != 0 {
        return Err(Error::Truncated);
    }
    let units: Vec<u16> = bytes[start..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let mut paths = Vec::new();
    let mut rest = &units[..];
    loop {
        match rest.iter().position(|&u| u == 0) {
            None => return Err(Error::Unterminated),
            Some(0) => break, // the ending nul
            Some(n) => {
                paths.push(String::from_utf16_lossy(&rest[..n]));
                rest = &rest[n + 1..];
            }
        }
    }
    if paths.is_empty() {
        return Err(Error::BadPath);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_files_round_trip() {
        let b = build(&[r"C:\a\one.txt", r"C:\a\two.txt"]).unwrap();
        assert_eq!(parse(&b).unwrap(), vec![r"C:\a\one.txt", r"C:\a\two.txt"]);
    }

    #[test]
    fn layout_is_the_documented_one() {
        let b = build(&["ab"]).unwrap();
        assert_eq!(&b[0..4], &20u32.to_le_bytes());
        assert_eq!(&b[16..20], &1u32.to_le_bytes());
        // "ab", nul, nul
        assert_eq!(&b[20..], &[b'a', 0, b'b', 0, 0, 0, 0, 0]);
        assert_eq!(b.len(), 28);
    }

    #[test]
    fn non_ascii_and_astral() {
        let p = "C:\\dir\\\u{00e9}t\u{00e9} \u{1f4c1}.txt";
        let b = build(&[p]).unwrap();
        assert_eq!(parse(&b).unwrap(), vec![p.to_string()]);
    }

    #[test]
    fn refuses_what_it_cannot_carry() {
        assert_eq!(build(&[]), Err(Error::BadPath));
        assert_eq!(build(&[""]), Err(Error::BadPath));
        assert_eq!(build(&["a\0b"]), Err(Error::BadPath));
    }

    #[test]
    fn refuses_a_bad_block() {
        assert_eq!(parse(&[0; 10]), Err(Error::Truncated));
        let mut b = build(&["ab"]).unwrap();
        // ANSI flag
        let mut ansi = b.clone();
        ansi[16] = 0;
        assert_eq!(parse(&ansi), Err(Error::Ansi));
        // names start past the end
        let mut far = b.clone();
        far[0] = 200;
        assert_eq!(parse(&far), Err(Error::Truncated));
        // an odd byte count
        b.push(0);
        assert_eq!(parse(&b), Err(Error::Truncated));
        // no ending nul: header plus "a" with no nul at all
        let mut open = build(&["a"]).unwrap();
        open.truncate(HEADER + 2);
        assert_eq!(parse(&open), Err(Error::Unterminated));
        // header with an empty list
        let mut none = build(&["a"]).unwrap();
        none.truncate(HEADER);
        none.extend_from_slice(&[0, 0]);
        assert_eq!(parse(&none), Err(Error::BadPath));
    }
}
