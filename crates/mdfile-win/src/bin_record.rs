//! The `$I…` record Windows keeps beside each `$R…` item in the Recycle Bin: how large
//! the item is, when it was deleted and where it came from. Read-only here: Windows
//! writes it.
//!
//! ```text
//! version 1 (before Windows 10): 1, size, deleted, 260 UTF-16 units
//! version 2:                     2, size, deleted, units (u32), that many UTF-16 units
//! ```
//!
//! The first three are 64-bit little-endian numbers, and the path ends with a zero.

/// The longest record there can be: a path of 32,767 units and its terminator.
pub const MAX_BYTES: usize = 28 + 2 * 32_768;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinRecord {
    /// Everything in the item, in bytes.
    pub size: u64,
    /// A FILETIME.
    pub deleted: i64,
    /// UTF-16, without the terminator. Long paths have a `\\?\` in front.
    pub original: Vec<u16>,
}

impl BinRecord {
    /// `None` for anything that is not one whole record.
    pub fn parse(bytes: &[u8]) -> Option<BinRecord> {
        let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
        let path = match number(0)? {
            1 => bytes.get(24..24 + 520)?,
            2 => {
                let units = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
                bytes.get(28..28usize.checked_add(units.checked_mul(2)?)?)?
            }
            _ => return None,
        };
        let units: Vec<u16> = path
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let end = units.iter().position(|unit| *unit == 0)?;
        Some(BinRecord {
            size: number(8)?,
            deleted: number(16)? as i64,
            original: units[..end].to_vec(),
        })
    }

    pub fn came_from(&self, path: &[u16]) -> bool {
        same_path(&self.original, path)
    }
}

/// Whether two absolute paths name one entry on a volume that ignores case: a `\\?\` in
/// front aside, and with every other character where it is.
pub fn same_path(one: &[u16], other: &[u16]) -> bool {
    let plain = |path: &[u16]| {
        const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
        path.strip_prefix(&VERBATIM).unwrap_or(path).to_vec()
    };
    let folded = |path: &[u16]| {
        char::decode_utf16(plain(path))
            .flat_map(|unit| match unit {
                Ok(letter) => letter.to_lowercase().map(u32::from).collect::<Vec<_>>(),
                // Half a character is only like itself.
                Err(lone) => vec![0x11_0000 + u32::from(lone.unpaired_surrogate())],
            })
            .collect::<Vec<u32>>()
    };
    folded(one) == folded(other)
}

/// The record's name for the item called `payload` in the bin, if that is one plain name
/// as Windows gives them.
pub fn record_name(payload: &str) -> Option<String> {
    let rest = payload
        .strip_prefix("$R")
        .or_else(|| payload.strip_prefix("$r"))?;
    let plain = !rest.is_empty()
        && !rest.ends_with(['.', ' '])
        && !rest
            .chars()
            .any(|c| c < ' ' || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
    plain.then(|| format!("$I{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn version_two(path: &[u16]) -> Vec<u8> {
        let mut bytes = 2u64.to_le_bytes().to_vec();
        bytes.extend(1234u64.to_le_bytes());
        bytes.extend(0x01DA_0000_0000_0001u64.to_le_bytes());
        bytes.extend((path.len() as u32 + 1).to_le_bytes());
        bytes.extend(path.iter().chain(&[0]).flat_map(|unit| unit.to_le_bytes()));
        bytes
    }

    #[test]
    fn both_versions_read_and_nothing_cut_short_does() {
        let path = units("C:\\a\\\u{1F4C4} ş.txt");
        let two = version_two(&path);
        let record = BinRecord::parse(&two).expect("a whole record");
        assert_eq!(record.size, 1234);
        assert_eq!(record.deleted, 0x01DA_0000_0000_0001);
        assert_eq!(record.original, path);
        for length in 0..two.len() {
            assert_eq!(BinRecord::parse(&two[..length]), None, "{length}");
        }

        let mut one = 1u64.to_le_bytes().to_vec();
        one.extend_from_slice(&two[8..24]);
        one.extend(path.iter().flat_map(|unit| unit.to_le_bytes()));
        one.resize(24 + 520, 0);
        assert_eq!(BinRecord::parse(&one), Some(record));
        assert_eq!(BinRecord::parse(&one[..543]), None);

        let mut unknown = two;
        unknown[0] = 3;
        assert_eq!(BinRecord::parse(&unknown), None);
        let mut huge = version_two(&path);
        huge[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(BinRecord::parse(&huge), None);
    }

    #[test]
    fn a_lone_surrogate_survives_and_matches_only_itself() {
        let odd = [units("C:\\"), vec![0xD800, u16::from(b'x')]].concat();
        let record = BinRecord::parse(&version_two(&odd)).expect("a whole record");
        assert!(record.came_from(&odd));
        assert!(!record.came_from(&units("C:\\\u{FFFD}x")));
    }

    #[test]
    fn paths_match_without_their_prefix_and_case() {
        let same = |a: &str, b: &str| same_path(&units(a), &units(b));
        assert!(same(r"\\?\C:\Ab\Ş.txt", r"c:\aB\ş.TXT"));
        assert!(!same(r"C:\ab", r"C:\ab."));
        assert!(!same(r"C:\ab", r"C:\ab\"));
        assert!(!same(r"C:\a\b", r"C:\a/b"));
    }

    #[test]
    fn only_a_plain_payload_name_has_a_record() {
        assert_eq!(record_name("$RABC123.txt").as_deref(), Some("$IABC123.txt"));
        assert_eq!(record_name("$RABC123").as_deref(), Some("$IABC123"));
        for name in [
            "$R", "", "$IABC123", "RABC123", r"$R..\x", "$R/x", "$RAB:s", "$Ra.", "$Ra ", "$Ra\n",
        ] {
            assert_eq!(record_name(name), None, "{name:?}");
        }
    }
}
