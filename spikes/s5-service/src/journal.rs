use crate::win::{Handle, invalid};
use std::{fmt, io};
use windows_sys::Win32::System::Ioctl::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Journal {
    pub id: u64,
    pub first: i64,
    pub next: i64,
    pub lowest_valid: i64,
}

impl Journal {
    pub fn can_replay(self, id: u64, cursor: i64) -> bool {
        self.history_gap(id, cursor).is_none() && cursor <= self.next
    }

    pub(crate) fn history_gap(self, id: u64, cursor: i64) -> Option<HistoryGap> {
        if id != self.id {
            Some(HistoryGap::NewId {
                saved: id,
                current: self.id,
            })
        } else if cursor < self.first.max(self.lowest_valid) {
            Some(HistoryGap::Trimmed {
                cursor,
                first: self.first,
                lowest_valid: self.lowest_valid,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HistoryGap {
    NewId {
        saved: u64,
        current: u64,
    },
    Trimmed {
        cursor: i64,
        first: i64,
        lowest_valid: i64,
    },
    EntryDeleted {
        cursor: i64,
    },
}

impl fmt::Display for HistoryGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NewId { saved, current } => {
                write!(f, "journal ID changed from {saved:#x} to {current:#x}")
            }
            Self::Trimmed {
                cursor,
                first,
                lowest_valid,
            } => {
                write!(
                    f,
                    "unread cursor {cursor} is older than retained history (FirstUsn {first}, LowestValidUsn {lowest_valid})"
                )
            }
            Self::EntryDeleted { cursor } => {
                write!(f, "journal entry at unread cursor {cursor} was deleted")
            }
        }
    }
}

pub fn query(handle: &Handle) -> io::Result<Journal> {
    let mut output = [0u8; 128];
    let n = handle.ioctl(FSCTL_QUERY_USN_JOURNAL, &[], &mut output)?;
    let bytes = &output[..n];
    Ok(Journal {
        id: field(bytes, 0)?,
        first: field(bytes, 8)?,
        next: field(bytes, 16)?,
        lowest_valid: field(bytes, 24)?,
    })
}

pub const NAME_REASONS: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_OLD_NAME
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_HARD_LINK_CHANGE;

#[derive(Debug, PartialEq, Eq)]
pub struct Record {
    pub version: u16,
    pub file: u128,
    pub parent: u128,
    pub usn: i64,
    pub reason: u32,
    pub attributes: u32,
    pub name: Vec<u16>,
}

pub fn field<T, const N: usize>(bytes: &[u8], offset: usize) -> io::Result<T>
where
    T: LittleEndian<N>,
{
    let field = bytes
        .get(offset..offset + N)
        .ok_or_else(|| invalid("truncated field"))?;
    Ok(T::decode(field.try_into().unwrap()))
}

pub trait LittleEndian<const N: usize> {
    fn decode(bytes: [u8; N]) -> Self;
}
macro_rules! le {
    ($ty:ty, $n:literal) => {
        impl LittleEndian<$n> for $ty {
            fn decode(bytes: [u8; $n]) -> Self {
                Self::from_le_bytes(bytes)
            }
        }
    };
}
le!(u16, 2);
le!(u32, 4);
le!(u64, 8);
le!(i64, 8);
le!(u128, 16);

pub fn records(mut bytes: &[u8]) -> io::Result<Vec<Record>> {
    let mut result = Vec::new();
    while !bytes.is_empty() {
        let len = field::<u32, 4>(bytes, 0)? as usize;
        let version = field::<u16, 2>(bytes, 4)?;
        let row = bytes
            .get(..len)
            .ok_or_else(|| invalid("truncated USN record"))?;
        let (file, parent, usn_offset) = match version {
            2 if len >= 60 => (
                field::<u64, 8>(row, 8)?.into(),
                field::<u64, 8>(row, 16)?.into(),
                24,
            ),
            3 if len >= 76 => (field(row, 8)?, field(row, 24)?, 40),
            _ => {
                return Err(invalid(&format!(
                    "unsupported USN record V{version} ({len} bytes)"
                )));
            }
        };
        let name_len = usize::from(field::<u16, 2>(row, usn_offset + 32)?);
        let name_offset = usize::from(field::<u16, 2>(row, usn_offset + 34)?);
        if name_len % 2 != 0 || (name_len != 0 && name_offset < usn_offset + 36) {
            return Err(invalid("invalid USN filename"));
        }
        let name = row
            .get(name_offset..name_offset + name_len)
            .ok_or_else(|| invalid("truncated USN filename"))?;
        result.push(Record {
            version,
            file,
            parent,
            usn: field(row, usn_offset)?,
            reason: field(row, usn_offset + 16)?,
            attributes: field(row, usn_offset + 28)?,
            name: name
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect(),
        });
        bytes = &bytes[len..];
    }
    Ok(result)
}

pub fn read(
    handle: &Handle,
    code: u32,
    id: u64,
    start: i64,
    reasons: u32,
    buffer: &mut [u8],
) -> io::Result<(i64, Vec<Record>)> {
    // READ_USN_JOURNAL_DATA_V1, encoded without reading any Rust padding.
    let mut input = [0u8; 48];
    input[..8].copy_from_slice(&start.to_le_bytes());
    input[8..12].copy_from_slice(&reasons.to_le_bytes());
    input[32..40].copy_from_slice(&id.to_le_bytes());
    input[40..42].copy_from_slice(&2u16.to_le_bytes());
    input[42..44].copy_from_slice(&3u16.to_le_bytes());
    let n = match handle.ioctl(code, &input, buffer) {
        Err(error)
            if error.raw_os_error() == Some(87) && code == FSCTL_READ_UNPRIVILEGED_USN_JOURNAL =>
        {
            handle.ioctl(code, &input[..40], buffer)? // READ_USN_JOURNAL_DATA_V0
        }
        result => result?,
    };
    let cursor = field(&buffer[..n], 0)?;
    Ok((cursor, records(&buffer[8..n])?))
}

pub fn enumerate(handle: &Handle) -> io::Result<(u64, Vec<Record>)> {
    let mut input = [0u8; 24]; // MFT_ENUM_DATA_V0
    input[16..24].copy_from_slice(&i64::MAX.to_le_bytes());
    let mut buffer = vec![0; 256 * 1024];
    let n = handle.ioctl(FSCTL_ENUM_USN_DATA, &input, &mut buffer)?;
    Ok((field(&buffer[..n], 0)?, records(&buffer[8..n])?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_and_wrap_invalidate_the_cursor() {
        let journal = Journal {
            id: 7,
            first: 100,
            lowest_valid: 80,
            next: 200,
        };
        assert!(journal.can_replay(7, 100));
        assert!(journal.can_replay(7, 200));
        assert!(!journal.can_replay(7, 99));
        assert!(!journal.can_replay(7, 201));
        assert!(!journal.can_replay(8, 120));
        let restamped = Journal {
            lowest_valid: 110,
            ..journal
        };
        assert!(!restamped.can_replay(7, 105));
        assert!(restamped.can_replay(7, 110));
    }

    #[test]
    fn decodes_a_v2_name_and_rejects_a_truncated_record() {
        let mut row = [0; 64];
        row[..4].copy_from_slice(&64u32.to_le_bytes());
        row[4] = 2;
        row[8] = 9;
        row[16] = 5;
        row[56] = 2;
        row[58] = 60;
        row[60] = b'x';
        let parsed = records(&row).unwrap();
        assert_eq!((parsed[0].file, parsed[0].parent), (9, 5));
        assert_eq!(parsed[0].name, [u16::from(b'x')]);
        assert!(records(&row[..61]).is_err());
    }
}
