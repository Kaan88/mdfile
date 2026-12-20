use crate::memory::LiveMemory;
use crate::mft::{Files, Link, indexed_namespace};
use crate::win::{Volume, invalid};
use sha2::{Digest, Sha256};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};

const MAGIC: &[u8; 8] = b"MDFS5I03";
const PREVIOUS_MAGIC: &[u8; 8] = b"MDFS5I02";
const HASH_BYTES: u64 = 32;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILES: u64 = 20_000_000;
const MAX_NAMES: u64 = 32_000_000;
const MAX_DECODED: u64 = 6 * 1024 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    files: u64,
    names: u64,
    bytes: u64,
    decoded: u64,
}

impl Limits {
    pub fn for_mft(slots: u64) -> Self {
        // Include unused slots, allow MFT growth and room for multiple names per slot.
        let files = slots
            .saturating_add(slots / 8)
            .saturating_add(65_536)
            .min(MAX_FILES);
        Self {
            files,
            names: (2 * files).min(MAX_NAMES),
            bytes: (128 * files).min(MAX_BYTES),
            decoded: (288 * files).min(MAX_DECODED),
        }
    }
}

pub(crate) struct Snapshot {
    pub id: u64,
    pub cursor: i64,
    pub files: Files,
    pub bytes: u64,
}

struct Budget {
    limits: Limits,
    names: u64,
    decoded: u64,
    bytes: u64,
}

impl Budget {
    fn new(limits: Limits, files: u64, header: u64) -> io::Result<Self> {
        check_limit("file-count", files, limits.files)?;
        let budget = Self {
            limits,
            decoded: 96 * files,
            bytes: header + 10 * files,
            names: 0,
        };
        budget.check_sizes()?;
        Ok(budget)
    }

    fn name(&mut self, units: usize) -> io::Result<()> {
        self.names += 1;
        let bytes = 2 * units as u64;
        // Charge for the link, allocation overhead and UTF-16 data, in addition to map entries.
        self.decoded += 48 + bytes;
        self.bytes += 11 + bytes;
        check_limit("name-count", self.names, self.limits.names)?;
        self.check_sizes()
    }

    fn check_sizes(&self) -> io::Result<()> {
        check_limit("estimated decoded bytes", self.decoded, self.limits.decoded)?;
        check_limit("encoded bytes", self.bytes + HASH_BYTES, self.limits.bytes)
    }
}

fn check_limit(metric: &str, used: u64, limit: u64) -> io::Result<()> {
    if used > limit {
        return Err(invalid(&format!(
            "snapshot {metric} limit exceeded ({used} > {limit})"
        )));
    }
    Ok(())
}

fn take<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_u16(input: &mut impl Read) -> io::Result<u16> {
    Ok(u16::from_le_bytes(take(input)?))
}
fn read_u64(input: &mut impl Read) -> io::Result<u64> {
    Ok(u64::from_le_bytes(take(input)?))
}
fn write_u16(out: &mut impl Write, value: u16) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}
fn write_u64(out: &mut impl Write, value: u64) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn digest(mut input: impl Read, mut len: u64) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = [0; 64 * 1024];
    while len != 0 {
        let n = len.min(buf.len() as u64) as usize;
        input.read_exact(&mut buf[..n])?;
        hasher.update(&buf[..n]);
        len -= n as u64;
    }
    Ok(hasher.finalize().into())
}

pub(crate) fn decode(
    mut file: impl Read + Seek,
    bytes: u64,
    volume: &Volume,
    limits: Limits,
    memory: LiveMemory,
) -> io::Result<Snapshot> {
    memory.require("snapshot read buffer", 1 << 20)?;
    check_limit("encoded bytes", bytes, limits.bytes)?;
    if bytes < HASH_BYTES + 38 {
        return Err(invalid("snapshot file is too short"));
    }
    let payload_len = bytes - HASH_BYTES;
    let calculated = digest(&mut file, payload_len)?;
    if calculated != take::<32>(&mut file)? {
        return Err(invalid("snapshot SHA-256 mismatch"));
    }
    file.rewind()?;
    // The caller pins the same file with no write sharing throughout both passes.
    let mut input = BufReader::with_capacity(1 << 20, file.take(payload_len));
    let format = take::<8>(&mut input)?;
    if &format != MAGIC && &format != PREVIOUS_MAGIC {
        return Err(invalid("unrecognized snapshot format"));
    }
    let guid_len = usize::from(read_u16(&mut input)?);
    if guid_len != volume.guid.len() {
        return Err(invalid("wrong volume GUID length"));
    }
    let mut guid = vec![0; guid_len];
    input.read_exact(&mut guid)?;
    if !guid.eq_ignore_ascii_case(volume.guid.as_bytes())
        || u32::from_le_bytes(take(&mut input)?) != volume.serial
    {
        return Err(invalid("snapshot is for another volume"));
    }
    let id = read_u64(&mut input)?;
    let cursor = i64::from_le_bytes(take(&mut input)?);
    let file_count = read_u64(&mut input)?;
    let header = 38 + guid_len as u64;
    let min_file_bytes = if &format == MAGIC { 10 } else { 23 };
    if file_count > payload_len.saturating_sub(header) / min_file_bytes {
        return Err(invalid("snapshot file count exceeds file size"));
    }
    let mut budget = Budget::new(limits, file_count, header)?;
    let mut files = Files::new();
    for index in 0..file_count {
        if index % 1024 == 0 {
            memory.require("decoded snapshot file map", 2 << 20)?;
        }
        let frn = read_u64(&mut input)?;
        let names = read_u16(&mut input)?;
        // In V3 an entry with no names persists a quarantined file without exposing it to FIND.
        if names == 0 && &format == PREVIOUS_MAGIC {
            return Err(invalid("snapshot FILE has no names"));
        }
        let mut links = Vec::new();
        for index in 0..names {
            if index != 0 && index % 1024 == 0 {
                memory.require("decoded snapshot links", 2 << 20)?;
            }
            let parent = read_u64(&mut input)?;
            let [namespace] = take(&mut input)?;
            let units = usize::from(read_u16(&mut input)?);
            if !(1..=255).contains(&units) || !indexed_namespace(namespace) {
                return Err(invalid("invalid saved name"));
            }
            budget.name(units)?;
            let name = (0..units)
                .map(|_| read_u16(&mut input))
                .collect::<io::Result<_>>()?;
            links.push(Link {
                parent,
                namespace,
                name,
            });
        }
        if files.insert(frn, links).is_some() {
            return Err(invalid("duplicate saved FILE reference"));
        }
    }
    if input.read(&mut [0])? != 0 {
        return Err(invalid("trailing snapshot data"));
    }
    memory.require("decoded snapshot file map", 0)?;
    Ok(Snapshot {
        id,
        cursor,
        files,
        bytes,
    })
}

pub(crate) fn encode(
    file: &mut (impl Read + Write + Seek),
    volume: &Volume,
    id: u64,
    cursor: i64,
    files: &Files,
    limits: Limits,
) -> io::Result<u64> {
    let mut budget = Budget::new(limits, files.len() as u64, 38 + volume.guid.len() as u64)?;
    let mut out = BufWriter::with_capacity(1 << 20, &mut *file);
    out.write_all(MAGIC)?;
    write_u16(&mut out, volume.guid.len() as u16)?;
    out.write_all(volume.guid.as_bytes())?;
    out.write_all(&volume.serial.to_le_bytes())?;
    write_u64(&mut out, id)?;
    out.write_all(&cursor.to_le_bytes())?;
    write_u64(&mut out, files.len() as u64)?;
    for (&frn, links) in files {
        write_u64(&mut out, frn)?;
        write_u16(
            &mut out,
            u16::try_from(links.len()).map_err(|_| invalid("too many NTFS names"))?,
        )?;
        for link in links {
            budget.name(link.name.len())?;
            write_u64(&mut out, link.parent)?;
            out.write_all(&[link.namespace])?;
            write_u16(&mut out, link.name.len() as u16)?;
            for &unit in &link.name {
                write_u16(&mut out, unit)?;
            }
        }
    }
    out.flush()?;
    drop(out);
    let len = file.stream_position()?;
    file.rewind()?;
    let hash = digest(&mut *file, len)?;
    file.write_all(&hash)?;
    Ok(len + HASH_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn volume() -> Volume {
        Volume {
            root: "C:\\".into(),
            guid: "s5-test-volume".into(),
            serial: 19,
        }
    }

    fn limits() -> Limits {
        Limits::for_mft(16)
    }

    #[test]
    fn verifies_the_cursor_and_names_before_replay() {
        let volume = volume();
        let files = Files::from([(
            3,
            vec![Link {
                parent: 5,
                namespace: 3,
                name: vec![120, 121].into_boxed_slice(),
            }],
        )]);
        let mut file = Cursor::new(Vec::new());
        let len = encode(&mut file, &volume, 23, 47, &files, limits()).unwrap();
        file.rewind().unwrap();
        let decoded = decode(&mut file, len, &volume, limits(), LiveMemory::default()).unwrap();
        assert_eq!((decoded.id, decoded.cursor, decoded.files), (23, 47, files));
        let mut bytes = file.into_inner();
        bytes[22 + volume.guid.len()] ^= 1; // cursor byte
        let err = decode(
            Cursor::new(bytes),
            len,
            &volume,
            limits(),
            LiveMemory::default(),
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("SHA-256 mismatch"));
    }

    #[test]
    fn snapshot_preserves_quarantine_without_saved_names() {
        let volume = volume();
        let files = Files::from([(3, Vec::new())]);
        let mut file = Cursor::new(Vec::new());
        let len = encode(&mut file, &volume, 23, 47, &files, limits()).unwrap();
        file.rewind().unwrap();
        let decoded = decode(&mut file, len, &volume, limits(), LiveMemory::default()).unwrap();
        assert!(decoded.files[&3].is_empty());
        assert_eq!(decoded.cursor, 47);
    }

    #[test]
    fn rejects_size_limits_and_invalid_counts_with_matching_digest() {
        let volume = volume();
        assert!(
            decode(
                Cursor::new(Vec::new()),
                MAX_BYTES + 1,
                &volume,
                limits(),
                LiveMemory::default()
            )
            .is_err()
        );
        let mut file = Cursor::new(Vec::new());
        let len = encode(&mut file, &volume, 0, 0, &Files::new(), limits()).unwrap();
        let mut bytes = file.into_inner();
        let count = 30 + volume.guid.len();
        bytes[count..count + 8].copy_from_slice(&MAX_FILES.saturating_add(1).to_le_bytes());
        let payload = len as usize - HASH_BYTES as usize;
        let hash = Sha256::digest(&bytes[..payload]);
        bytes[payload..].copy_from_slice(&hash);
        let err = decode(
            Cursor::new(bytes),
            len,
            &volume,
            limits(),
            LiveMemory::default(),
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("file count"));
        assert!(Budget::new(limits(), MAX_FILES + 1, 38).is_err());
    }

    #[test]
    fn reports_each_limit_and_gives_large_volumes_headroom() {
        let large = Limits::for_mft(6_060_295);
        assert!(large.files > 6_060_295);
        assert!(large.decoded > 1024 * 1024 * 1024);
        let hard = Limits::for_mft(u64::MAX);
        assert_eq!(
            (hard.files, hard.names, hard.bytes, hard.decoded),
            (
                MAX_FILES,
                MAX_NAMES,
                MAX_BYTES,
                MAX_DECODED.min(MAX_FILES * 288)
            )
        );
        let mut budget = Budget {
            limits: Limits {
                files: 1,
                names: 1,
                bytes: 83,
                decoded: 220,
            },
            names: 0,
            bytes: 38,
            decoded: 96,
        };
        budget.name(1).unwrap();
        assert!(
            budget
                .name(1)
                .unwrap_err()
                .to_string()
                .contains("name-count")
        );
        budget.limits.names = 10;
        assert!(
            budget
                .check_sizes()
                .unwrap_err()
                .to_string()
                .contains("encoded bytes")
        );
        budget.limits.decoded = 100;
        assert!(
            budget
                .check_sizes()
                .unwrap_err()
                .to_string()
                .contains("estimated decoded bytes")
        );
    }

    #[test]
    #[ignore = "six-million-name CPU and private-memory measurement"]
    fn six_million_service_names() {
        use crate::{search::Search, win::memory_usage};
        use std::collections::BTreeSet;
        use std::time::Instant;
        const COUNT: u64 = 6_000_000;
        const NEEDLE: &str = "s5-timed-fixture";
        let before = memory_usage().unwrap().private_bytes;
        let mut files = Files::new();
        for id in 0..COUNT {
            let prefix = if id % 170_000 == 0 && id / 170_000 < 35 {
                NEEDLE
            } else {
                "normal-documents"
            };
            let text = format!("{prefix}-{id:07}-sample.txt");
            files.insert(
                id,
                vec![Link {
                    parent: 5,
                    namespace: 1,
                    name: text.encode_utf16().collect(),
                }],
            );
        }
        let files_memory = memory_usage().unwrap().private_bytes;
        let start = Instant::now();
        let search = Search::build(&files, LiveMemory::default()).unwrap();
        let build_ms = start.elapsed().as_secs_f64() * 1000.0;
        let indexed_memory = memory_usage().unwrap().private_bytes;
        let mut old_ms = Vec::new();
        let mut packed_ms = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let hits = files
                .values()
                .flatten()
                .filter(|link| {
                    link.name.iter().all(|&c| c < 128)
                        && link.name.windows(NEEDLE.len()).any(|units| {
                            units
                                .iter()
                                .zip(NEEDLE.bytes())
                                .all(|(&unit, byte)| (unit as u8).to_ascii_lowercase() == byte)
                        })
                })
                .count();
            old_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            let start = Instant::now();
            let matches = search.find(&files, &BTreeSet::new(), NEEDLE, 1200);
            packed_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!((hits, matches.total, matches.rows.len()), (35, 35, 35));
        }
        old_ms.sort_by(f64::total_cmp);
        packed_ms.sort_by(f64::total_cmp);
        let units = "normal-documents-0000000-sample.txt".len();
        let len = 38 + volume().guid.len() as u64 + HASH_BYTES + COUNT * (21 + 2 * units as u64);
        let mut encoded = Cursor::new(Vec::with_capacity(len as usize));
        let start = Instant::now();
        let written = encode(
            &mut encoded,
            &volume(),
            23,
            47,
            &files,
            Limits::for_mft(COUNT),
        )
        .unwrap();
        let encode_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(written, len);
        assert_eq!(encoded.get_ref().len(), len as usize);
        println!(
            "names={COUNT} utf16_units={units} snapshot_bytes={written} bytes_per_name={:.2} encode_ms={encode_ms:.2} private_baseline={before} private_files={files_memory} private_with_search={indexed_memory} private_with_snapshot={} search_build_ms={build_ms:.2} old_ms={old_ms:?} packed_ms={packed_ms:?}",
            written as f64 / COUNT as f64,
            memory_usage().unwrap().private_bytes
        );
    }
}
