//! The operation journal: append-only, versioned, checksummed lines with sequence
//! numbers (PLAN §5.4).
//!
//! The journal records **transitions, not just completions** (review §5): the plan,
//! each destination's identity, completed copies, verification, the permission to
//! delete a source, and the deletion itself. Ordinary copy completions are batched
//! (start from 64–256 lines or 100–250 ms); everything else is flushed at its own
//! boundary, and no destructive step runs before the journal is flushed.
//!
//! Line format, one per `\n`-terminated line:
//!
//! ```text
//! MDFILE1 <seq> <checksum-hex16> <json>
//! ```
//!
//! A torn tail (a crash mid-append) fails its checksum, and the parse stops there:
//! recovery accepts only valid records. Same-process reads see appended but
//! unflushed lines; a crash loses those with everything else volatile.
//!
//! Known gap, recorded honestly: names are stored as UTF-8 text. Windows names with
//! unpaired surrogates cannot round-trip UTF-8, so the planner refuses such
//! operations up front rather than write a lossy journal. Acceptance gate 18
//! (unusual UTF-16 names) widens this in a later M3 slice.

use super::OpKind;
use super::fs::{FileIdentity, Fs, VolumeId};
use std::io;
use std::path::Path;
use std::time::Instant;

/// The journal line format version this module writes and accepts.
pub const FORMAT_VERSION: u32 = 1;

/// The first batch-flush threshold in lines (PLAN §5.4: start from 64–256).
pub const BATCH_LINES: usize = 64;
/// The first batch-flush threshold in milliseconds (PLAN §5.4: 100–250 ms).
pub const BATCH_MILLIS: u64 = 250;

/// One journalled transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// First line of a journal. `kind` names the operation; an undo names the
    /// kind it undoes.
    Header { kind: OpKind },
    /// The plan, before anything is written. Steps carry the destinations, the
    /// sources with their identities, and the sizes; nothing here is a result.
    Plan { steps: Vec<super::plan::Step> },
    /// A destination's identity, taken from the destination handle when the
    /// first stream started.
    DestIdentity { step: usize, identity: FileIdentity },
    /// One file finished copying. Batched.
    Copied {
        step: usize,
        size: u64,
        fingerprint: Vec<u8>,
    },
    /// The copy was flushed and its content confirmed against the source.
    Verified { step: usize },
    /// The permission to delete a source, written and flushed before the
    /// deletion. Carries the content fingerprint the source was confirmed against,
    /// and its identity where the volume has one.
    DeleteIntent {
        step: usize,
        source: String,
        identity: Option<FileIdentity>,
        fingerprint: Vec<u8>,
    },
    /// The source is gone, deleted through the verified hold.
    SourceDeleted { step: usize },
    /// A rename completed (`Renamed` covers same-volume moves; a case-only
    /// rename through an intermediate name writes one line per rename).
    Renamed {
        step: usize,
        from: String,
        to: String,
    },
    /// A keep-both decision moved a step's planned destination to a fresh
    /// name before anything was written there. Not a filesystem rename: the
    /// step's own record (Copied, FolderCreated, Renamed) carries the actual
    /// paths it used.
    Retargeted {
        step: usize,
        from: String,
        to: String,
    },
    /// A planned directory exists after `create_dir`.
    FolderCreated { step: usize, path: String },
    /// The planned directory was there already; what the operation puts in it joins
    /// what it held. It is not the operation's to remove or to date. `in_doubt`: a
    /// resumed run found it where the plan was to make one, so the interrupted run may
    /// have made it.
    FolderMerged {
        step: usize,
        path: String,
        in_doubt: bool,
    },
    /// Something the request named and the operation did not do: refused while
    /// planning, or skipped because its name was taken. `step` is set when a step of
    /// this plan was skipped while running.
    LeftOut {
        step: Option<usize>,
        path: String,
        reason: String,
        /// Skipped by the owner's decision, not refused by mdfile.
        by_choice: bool,
    },
    /// Something a finished copy could not keep.
    Lost { path: String, reason: String },
    /// A directory's times and attributes were applied after its contents.
    DirTimesApplied { step: usize },
    /// An empty source (or undo) directory was removed. `times` and `attrs`
    /// carry the directory's own, so undo can recreate a moved source folder as
    /// it was (PLAN §5.4: a source folder is gone: recreate it).
    DirRemoved {
        step: usize,
        path: String,
        times: super::fs::Times,
        attrs: super::fs::Attrs,
    },
    /// A cancel was requested; the in-flight file ended cancelled.
    Cancelled { step: usize },
    /// One item failed and the job went on (or stopped) without it.
    ItemFailed { step: usize, reason: String },
    /// A real-name file whose ownership or contents could not be established.
    /// It is kept and reported, never deleted on metadata alone (review §4).
    UncertainFile { step: usize, path: String },
    /// Last line. `completed` is true only when every planned step finished.
    Done { completed: bool },
}

impl Record {
    /// Records the writer must not batch, because a later invariant or a
    /// destructive boundary reads up to them.
    fn batchable(&self) -> bool {
        matches!(self, Record::Copied { .. } | Record::FolderMerged { .. })
    }

    fn kind_tag(&self) -> &'static str {
        match self {
            Record::Header { .. } => "H",
            Record::Plan { .. } => "P",
            Record::DestIdentity { .. } => "I",
            Record::Copied { .. } => "C",
            Record::Verified { .. } => "V",
            Record::DeleteIntent { .. } => "D",
            Record::SourceDeleted { .. } => "X",
            Record::Renamed { .. } => "R",
            Record::Retargeted { .. } => "G",
            Record::FolderCreated { .. } => "F",
            Record::FolderMerged { .. } => "M",
            Record::LeftOut { .. } => "L",
            Record::Lost { .. } => "S",
            Record::DirTimesApplied { .. } => "T",
            Record::DirRemoved { .. } => "E",
            Record::Cancelled { .. } => "K",
            Record::ItemFailed { .. } => "!",
            Record::UncertainFile { .. } => "U",
            Record::Done { .. } => "Z",
        }
    }
}

/// FNV-1a 64-bit, the journal's line checksum. It detects torn tails and bit
/// rot; it is not a content fingerprint.
fn checksum(seq: u64, kind: &str, payload: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seq.to_le_bytes().iter().chain(kind.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for byte in payload.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

// ---- hand-rolled JSON, enough for these records ----

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A name or path the journal cannot record losslessly. The planner refuses the
/// operation before anything is written rather than store a replacement name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameNotRepresentable;

pub fn path_to_json(path: &std::path::Path) -> Result<String, NameNotRepresentable> {
    // Component-wise so a single bad name is found, but the whole path is
    // stored as one string (the engine only ever compares stored paths back).
    match path.to_str() {
        Some(text) if path.to_string_lossy() == text => Ok(json_string(text)),
        _ => Err(NameNotRepresentable),
    }
}

fn serialize(record: &Record) -> Result<String, NameNotRepresentable> {
    let mut body = String::new();
    match record {
        Record::Header { kind } => {
            body.push_str(&format!("{{\"kind\":\"{}\"}}", kind.tag()));
        }
        Record::Plan { steps } => {
            body.push_str("{\"steps\":[");
            for (i, step) in steps.iter().enumerate() {
                if i > 0 {
                    body.push(',');
                }
                body.push_str(&step.to_json()?);
            }
            body.push_str("]}");
        }
        Record::DestIdentity { step, identity } => {
            body.push_str(&format!(
                "{{\"step\":{},\"identity\":{}}}",
                step,
                identity_json(*identity)
            ));
        }
        Record::Copied {
            step,
            size,
            fingerprint,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"size\":{},\"fp\":\"{}\"}}",
                step,
                size,
                hex(fingerprint)
            ));
        }
        Record::Verified { step } => {
            body.push_str(&format!("{{\"step\":{}}}", step));
        }
        Record::DeleteIntent {
            step,
            source,
            identity,
            fingerprint,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"source\":{},\"identity\":{},\"fp\":\"{}\"}}",
                step,
                json_string(source),
                identity.map_or_else(|| "null".to_string(), identity_json),
                hex(fingerprint)
            ));
        }
        Record::SourceDeleted { step } => {
            body.push_str(&format!("{{\"step\":{}}}", step));
        }
        Record::Renamed { step, from, to } => {
            body.push_str(&format!(
                "{{\"step\":{},\"from\":{},\"to\":{}}}",
                step,
                json_string(from),
                json_string(to)
            ));
        }
        Record::Retargeted { step, from, to } => {
            body.push_str(&format!(
                "{{\"step\":{},\"from\":{},\"to\":{}}}",
                step,
                json_string(from),
                json_string(to)
            ));
        }
        Record::LeftOut {
            step,
            path,
            reason,
            by_choice,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"path\":{},\"reason\":{},\"choice\":{}}}",
                step.map_or_else(|| "null".to_string(), |step| step.to_string()),
                json_string(path),
                json_string(reason),
                by_choice
            ));
        }
        Record::Lost { path, reason } => {
            body.push_str(&format!(
                "{{\"path\":{},\"reason\":{}}}",
                json_string(path),
                json_string(reason)
            ));
        }
        Record::FolderMerged {
            step,
            path,
            in_doubt,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"path\":{},\"doubt\":{}}}",
                step,
                json_string(path),
                in_doubt
            ));
        }
        Record::FolderCreated { step, path } => {
            body.push_str(&format!(
                "{{\"step\":{},\"path\":{}}}",
                step,
                json_string(path)
            ));
        }
        Record::DirTimesApplied { step } => {
            body.push_str(&format!("{{\"step\":{}}}", step));
        }
        Record::DirRemoved {
            step,
            path,
            times,
            attrs,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"path\":{},\"created\":{},\"modified\":{},\"attrs\":{}}}",
                step,
                json_string(path),
                times.created,
                times.modified,
                attrs.only(super::fs::Attrs::KEPT_BY_FOLDERS).bits()
            ));
        }
        Record::Cancelled { step } => {
            body.push_str(&format!("{{\"step\":{}}}", step));
        }
        Record::ItemFailed { step, reason } => {
            body.push_str(&format!(
                "{{\"step\":{},\"reason\":{}}}",
                step,
                json_string(reason)
            ));
        }
        Record::UncertainFile { step, path } => {
            body.push_str(&format!(
                "{{\"step\":{},\"path\":{}}}",
                step,
                json_string(path)
            ));
        }
        Record::Done { completed } => {
            body.push_str(&format!("{{\"completed\":{}}}", completed));
        }
    }
    Ok(body)
}

fn identity_json(identity: FileIdentity) -> String {
    let file = format!("{:032x}", identity.file);
    format!("{{\"vol\":{},\"file\":\"{}\"}}", identity.volume.0, file)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// One parsed journal line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalEntry {
    pub seq: u64,
    pub record: Record,
}

/// Why a journal read stopped where it did. [`JournalEnd::TornTail`] is the
/// expected end of an interrupted run; [`JournalEnd::UnknownRecord`] means
/// the journal carries a record kind this build does not know — a newer
/// build wrote it, and no decision may be made from a prefix that stops
/// there (review §5: recovery accepts only records it understands).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalEnd {
    Complete,
    TornTail,
    UnknownRecord { seq: u64, kind: String },
}

/// Parse journal lines, stopping at the first invalid one. A checksum
/// failure or truncated line is a torn tail; a record kind this build does
/// not know is reported as [`JournalEnd::UnknownRecord`] so callers can
/// refuse rather than act on a prefix.
pub fn parse_lines_checked(lines: &[Vec<u8>]) -> (Vec<JournalEntry>, JournalEnd) {
    let mut out = Vec::new();
    let mut end = JournalEnd::Complete;
    for line in lines {
        let Some(text) = std::str::from_utf8(line).ok() else {
            end = JournalEnd::TornTail;
            break;
        };
        match parse_line(text) {
            Ok(entry) => out.push(entry),
            Err(ParseStop::Torn) => {
                end = JournalEnd::TornTail;
                break;
            }
            Err(ParseStop::Unknown { seq, kind }) => {
                end = JournalEnd::UnknownRecord { seq, kind };
                break;
            }
        }
    }
    (out, end)
}

/// The valid prefix of a journal, ignoring why it stopped (the sweeps' tree
/// checks use this; decision-making code uses [`read_journal_checked`]).
pub fn parse_lines(lines: &[Vec<u8>]) -> Vec<JournalEntry> {
    parse_lines_checked(lines).0
}

/// Why one line could not be parsed.
enum ParseStop {
    /// A torn tail or corrupt line: everything from here on is unverifiable.
    Torn,
    /// A record kind this build does not know, with a VALID checksum: a
    /// newer build wrote this journal.
    Unknown { seq: u64, kind: String },
}

fn parse_line(line: &str) -> Result<JournalEntry, ParseStop> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut parts = line.splitn(4, ' ');
    let tag = parts.next().ok_or(ParseStop::Torn)?;
    if tag != "MDFILE1" {
        return Err(ParseStop::Torn);
    }
    let seq: u64 = parts
        .next()
        .ok_or(ParseStop::Torn)?
        .parse()
        .map_err(|_| ParseStop::Torn)?;
    let sum = u64::from_str_radix(parts.next().ok_or(ParseStop::Torn)?, 16)
        .map_err(|_| ParseStop::Torn)?;
    let rest = parts.next().ok_or(ParseStop::Torn)?;
    let (kind, payload) = rest.split_once(' ').ok_or(ParseStop::Torn)?;
    if checksum(seq, kind, payload) != sum {
        return Err(ParseStop::Torn);
    }
    let record = parse_payload(kind, payload).ok_or_else(|| ParseStop::Unknown {
        seq,
        kind: kind.to_string(),
    })?;
    Ok(JournalEntry { seq, record })
}

// Minimal JSON field readers for the fixed shapes above. Every record's payload
// is flat, so a tiny scanner over `"key":value` pairs is enough.

fn field_str(payload: &str, key: &str) -> Option<String> {
    let marker = format!("\"{}\":", key);
    let start = payload.find(&marker)? + marker.len();
    let bytes = payload.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some(out),
            b'\\' => {
                let next = *bytes.get(i + 1)?;
                match next {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex_text = payload.get(i + 2..i + 6)?;
                        let value = u32::from_str_radix(hex_text, 16).ok()?;
                        out.push(char::from_u32(value)?);
                        i += 4;
                    }
                    _ => return None,
                }
                i += 2;
            }
            _ => {
                let ch = payload[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

fn field_u64(payload: &str, key: &str) -> Option<u64> {
    let text = field_raw(payload, key)?;
    text.parse().ok()
}

fn field_i64(payload: &str, key: &str) -> Option<i64> {
    let text = field_raw(payload, key)?;
    text.parse().ok()
}

fn field_usize(payload: &str, key: &str) -> Option<usize> {
    field_u64(payload, key).and_then(|v| usize::try_from(v).ok())
}

fn field_bool(payload: &str, key: &str) -> Option<bool> {
    match field_raw(payload, key)?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn field_identity(payload: &str, key: &str) -> Option<FileIdentity> {
    let marker = format!("\"{}\":", key);
    let start = payload.find(&marker)? + marker.len();
    if payload.as_bytes().get(start) != Some(&b'{') {
        return None;
    }
    let end = payload[start..].find('}')? + start;
    let object = &payload[start + 1..end];
    let volume = field_u64(object, "vol")?;
    let file_hex = field_str(object, "file")?;
    let file = u128::from_str_radix(&file_hex, 16).ok()?;
    Some(FileIdentity {
        volume: VolumeId(volume),
        file,
    })
}

fn field_raw(payload: &str, key: &str) -> Option<String> {
    let marker = format!("\"{}\":", key);
    let start = payload.find(&marker)? + marker.len();
    let bytes = payload.as_bytes();
    // Depth-aware scan: a value may be an array or object whose commas and
    // braces do not end it (the Plan record's step list).
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = payload.len();
    for (offset, byte) in bytes[start..].iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'{' | b'[' if !in_string => depth += 1,
            b'}' | b']' if !in_string => {
                if depth == 0 {
                    // The payload's own closing brace, not this value's.
                    end = start + offset;
                    break;
                }
                depth -= 1;
            }
            b',' if !in_string && depth == 0 => {
                end = start + offset;
                break;
            }
            _ => {}
        }
    }
    let text = payload.get(start..end)?;
    let text = text.trim_matches('"');
    Some(text.to_string())
}

fn parse_payload(kind: &str, payload: &str) -> Option<Record> {
    match kind {
        "H" => Some(Record::Header {
            kind: OpKind::from_tag(field_str(payload, "kind")?.as_str())?,
        }),
        "P" => {
            let steps_text = field_raw(payload, "steps")?;
            let mut steps = Vec::new();
            for chunk in split_top_level(&steps_text) {
                steps.push(super::plan::Step::from_json(&chunk)?);
            }
            Some(Record::Plan { steps })
        }
        "I" => Some(Record::DestIdentity {
            step: field_usize(payload, "step")?,
            identity: field_identity(payload, "identity")?,
        }),
        "C" => Some(Record::Copied {
            step: field_usize(payload, "step")?,
            size: field_u64(payload, "size")?,
            fingerprint: unhex(&field_str(payload, "fp")?)?,
        }),
        "V" => Some(Record::Verified {
            step: field_usize(payload, "step")?,
        }),
        "D" => Some(Record::DeleteIntent {
            step: field_usize(payload, "step")?,
            source: field_str(payload, "source")?,
            identity: match field_raw(payload, "identity")?.as_str() {
                "null" => None,
                _ => Some(field_identity(payload, "identity")?),
            },
            fingerprint: unhex(&field_str(payload, "fp")?)?,
        }),
        "X" => Some(Record::SourceDeleted {
            step: field_usize(payload, "step")?,
        }),
        "R" => Some(Record::Renamed {
            step: field_usize(payload, "step")?,
            from: field_str(payload, "from")?,
            to: field_str(payload, "to")?,
        }),
        "G" => Some(Record::Retargeted {
            step: field_usize(payload, "step")?,
            from: field_str(payload, "from")?,
            to: field_str(payload, "to")?,
        }),
        "F" => Some(Record::FolderCreated {
            step: field_usize(payload, "step")?,
            path: field_str(payload, "path")?,
        }),
        "M" => Some(Record::FolderMerged {
            step: field_usize(payload, "step")?,
            path: field_str(payload, "path")?,
            in_doubt: field_bool(payload, "doubt")?,
        }),
        "L" => Some(Record::LeftOut {
            step: match field_raw(payload, "step")?.as_str() {
                "null" => None,
                _ => Some(field_usize(payload, "step")?),
            },
            path: field_str(payload, "path")?,
            reason: field_str(payload, "reason")?,
            by_choice: field_bool(payload, "choice")?,
        }),
        "S" => Some(Record::Lost {
            path: field_str(payload, "path")?,
            reason: field_str(payload, "reason")?,
        }),
        "T" => Some(Record::DirTimesApplied {
            step: field_usize(payload, "step")?,
        }),
        "E" => Some(Record::DirRemoved {
            step: field_usize(payload, "step")?,
            path: field_str(payload, "path")?,
            times: super::fs::Times {
                created: field_i64(payload, "created")?,
                modified: field_i64(payload, "modified")?,
            },
            attrs: super::fs::Attrs::folder_bits(field_u64(payload, "attrs").unwrap_or(0)),
        }),
        "K" => Some(Record::Cancelled {
            step: field_usize(payload, "step")?,
        }),
        "!" => Some(Record::ItemFailed {
            step: field_usize(payload, "step")?,
            reason: field_str(payload, "reason")?,
        }),
        "U" => Some(Record::UncertainFile {
            step: field_usize(payload, "step")?,
            path: field_str(payload, "path")?,
        }),
        "Z" => Some(Record::Done {
            completed: field_bool(payload, "completed")?,
        }),
        _ => None,
    }
}

/// Split `[a,b,c]`-style contents on commas that are not inside strings.
fn split_top_level(text: &str) -> Vec<String> {
    let inner = text
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .unwrap_or(text);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut current = String::new();
    for c in inner.chars() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_string => {
                current.push(c);
                escaped = true;
            }
            '"' => {
                in_string = !in_string;
                current.push(c);
            }
            '{' | '[' if !in_string => {
                depth += 1;
                current.push(c);
            }
            '}' | ']' if !in_string => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if !in_string && depth == 0 => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Writes records as checksummed lines through [`Fs`], batching ordinary copy
/// completions and flushing at destructive boundaries.
pub struct JournalWriter {
    path: std::path::PathBuf,
    next_seq: u64,
    pending: Vec<Vec<u8>>,
    oldest_pending: Option<Instant>,
    failed: bool,
    /// The failure hit the batch itself, so what it described never became durable.
    batch_failed: bool,
}

impl JournalWriter {
    /// Create the journal file exclusively and write the header plus the plan,
    /// flushed before anything is written to the disk (review §5: "Plan saved
    /// and flushed"). `preface` goes before the plan: what is known by then and must
    /// not be missing from a journal that has one.
    pub fn create(
        fs: &mut dyn Fs,
        path: &Path,
        kind: OpKind,
        preface: &[Record],
        steps: &[super::plan::Step],
    ) -> io::Result<Self> {
        fs.journal_open(path)?;
        let mut writer = JournalWriter {
            path: path.to_path_buf(),
            next_seq: 1,
            pending: Vec::new(),
            oldest_pending: None,
            failed: false,
            batch_failed: false,
        };
        writer.write_now(fs, &Record::Header { kind })?;
        for record in preface {
            writer.write_now(fs, record)?;
        }
        writer.write_now(
            fs,
            &Record::Plan {
                steps: steps.to_vec(),
            },
        )?;
        writer.flush(fs)?;
        Ok(writer)
    }

    /// Append a record. Copy completions may sit in the write buffer until the
    /// batch is due; everything else flushes the pending batch first.
    pub fn append(&mut self, fs: &mut dyn Fs, record: Record, now: Instant) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal previously failed"));
        }
        if record.batchable() {
            let line = self.prepare(&record)?;
            self.pending.push(line);
            if self.oldest_pending.is_none() {
                self.oldest_pending = Some(now);
            }
            if self.pending.len() >= BATCH_LINES {
                self.flush(fs)?;
            }
            return Ok(());
        }
        self.flush(fs)?;
        self.write_now(fs, &record)
    }

    /// True once a journal write or flush has failed: the runner checks this
    /// and stops, so no destructive work runs on a dead journal (PLAN §5.4).
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// How many batched records sit unflushed. A runner uses this to tell
    /// whether the copies it recorded since the last successful flush are
    /// durable: when a flush fails, everything still pending is.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Whether completions recorded since the last good flush are lost to a crash. A
    /// later line that failed on its own leaves the batch before it durable.
    pub fn batch_undurable(&self) -> bool {
        self.batch_failed || !self.pending.is_empty()
    }

    /// Flush the pending batch if BATCH_LINES or BATCH_MILLIS says it is due.
    pub fn flush_if_due(&mut self, fs: &mut dyn Fs, now: Instant) -> io::Result<()> {
        let due = match self.oldest_pending {
            Some(oldest) => {
                self.pending.len() >= BATCH_LINES
                    || now.duration_since(oldest).as_millis() >= u128::from(BATCH_MILLIS)
            }
            None => false,
        };
        if due {
            self.flush(fs)?;
        }
        Ok(())
    }

    /// Push every pending line to the device. A failure marks the writer
    /// failed: every later boundary refuses, so a lost line never silently
    /// reappears (PLAN §5.4: a journal failure stops destructive work).
    pub fn flush(&mut self, fs: &mut dyn Fs) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.oldest_pending = None;
        let mut lines = std::mem::take(&mut self.pending);
        for (offset, line) in lines.iter().enumerate() {
            if let Err(error) = fs.journal_append(&self.path, line) {
                // The un-written lines (this one included) go back to the
                // pending buffer: the copies they describe are already on
                // disk, and the journal must keep describing what was done
                // even through a failed flush (PLAN §5.4).
                self.pending = lines.split_off(offset);
                self.failed = true;
                self.batch_failed = true;
                return Err(error);
            }
        }
        if let Err(error) = fs.journal_flush(&self.path) {
            self.failed = true;
            self.batch_failed = true;
            return Err(error);
        }
        Ok(())
    }

    /// The destructive boundary: flush the batch, write one line now, flush it.
    /// A failure here stops destructive work; callers check the result.
    pub fn write_now(&mut self, fs: &mut dyn Fs, record: &Record) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal previously failed"));
        }
        self.flush(fs)?;
        let line = self.prepare(record)?;
        if let Err(error) = fs.journal_append(&self.path, &line) {
            self.failed = true;
            return Err(error);
        }
        if let Err(error) = fs.journal_flush(&self.path) {
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }

    fn prepare(&mut self, record: &Record) -> io::Result<Vec<u8>> {
        let seq = self.next_seq;
        self.next_seq += 1;
        let kind = record.kind_tag();
        let payload = serialize(record).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "journal cannot record a non-UTF-8 name losslessly",
            )
        })?;
        let sum = checksum(seq, kind, &payload);
        Ok(format!("MDFILE1 {} {:016x} {} {}\n", seq, sum, kind, payload).into_bytes())
    }
}

/// Read a journal back and parse its valid prefix, reporting why it stopped.
pub fn read_journal_checked(
    fs: &mut dyn Fs,
    path: &Path,
) -> io::Result<(Vec<JournalEntry>, JournalEnd)> {
    let lines = fs.journal_read(path)?;
    Ok(parse_lines_checked(&lines))
}

/// Read a journal back and parse its valid prefix, ignoring why it stopped.
pub fn read_journal(fs: &mut dyn Fs, path: &Path) -> io::Result<Vec<JournalEntry>> {
    let lines = fs.journal_read(path)?;
    Ok(parse_lines(&lines))
}

// ---- helpers shared with the step (de)serialization in `plan` ----

pub(crate) fn field_str_public(payload: &str, key: &str) -> Option<String> {
    field_str(payload, key)
}

pub(crate) fn field_u64_public(payload: &str, key: &str) -> Option<u64> {
    field_u64(payload, key)
}

pub(crate) fn field_i64_public(payload: &str, key: &str) -> Option<i64> {
    field_i64(payload, key)
}

pub(crate) fn field_bool_public(payload: &str, key: &str) -> Option<bool> {
    field_bool(payload, key)
}

pub(crate) fn field_identity_public(payload: &str, key: &str) -> Option<FileIdentity> {
    field_identity(payload, key)
}

pub(crate) fn identity_json_public(identity: FileIdentity) -> String {
    identity_json(identity)
}
