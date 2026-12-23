//! The operation journal: append-only, versioned, checksummed lines with sequence
//! numbers (PLAN §5.4).
//!
//! The journal records **transitions, not just completions** (review §5): the plan,
//! each destination's identity, completed copies, verification, the permission to
//! delete a source, and the deletion itself. Every line reaches the file at once. What
//! ordinary copies say is pushed to the device in batches (start from 64–256 lines or
//! 100–250 ms); everything else is flushed at its own boundary, and no destructive step
//! runs before the journal is flushed.
//!
//! Line format, one per `\n`-terminated line:
//!
//! ```text
//! MDFILE1 <seq> <checksum-hex16> <json>
//! ```
//!
//! A torn tail (a crash mid-append) fails its checksum or has no line end, and the parse
//! stops there:
//! recovery accepts only valid records, numbered without a gap. The one line read behind a
//! torn tail is [`Record::TakenOver`], which only ever stops recovery. Reads see appended
//! but unflushed lines, whether or not the process that wrote them still lives; a power
//! cut loses those with everything else volatile.
//!
//! Known gap, recorded honestly: names are stored as UTF-8 text. Windows names with
//! unpaired surrogates cannot round-trip UTF-8, so the planner refuses such
//! operations up front rather than write a lossy journal. Acceptance gate 18
//! (unusual UTF-16 names) widens this in a later M3 slice.

use super::OpKind;
use super::fs::{FileIdentity, Fs, JournalLine, VolumeId};
use std::io;
use std::path::{Path, PathBuf};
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
    /// first stream started. Batched for small files.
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
    /// Written and flushed before a [`Step::Replace`](super::plan::Step::Replace) renames
    /// anything: the old file to its backup or back again, or the new one to its name. The
    /// [`Record::Renamed`] with the same paths says that it was done.
    Moving {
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
    FolderCreated {
        step: usize,
        path: String,
        /// `None` where the volume has none.
        identity: Option<FileIdentity>,
    },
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
    /// Written ahead of the plan: `path` was taken when the job was planned, by
    /// `identity`, and both files are to be kept. What stands there is the owner's, and a
    /// step that still has this destination has not begun.
    NameTaken {
        path: String,
        identity: Option<FileIdentity>,
        /// Its size and modified date, so that a later "replace" is about this file as the
        /// owner was shown it. Older journals do not say.
        seen: Option<(u64, i64)>,
    },
    /// Written ahead of the plan: the owner's answer for every taken name that has none of
    /// its own is to keep both files.
    KeepsBoth,
    /// Written ahead of the plan: the owner's own answer for the name `path`, taken or not.
    /// It comes before what [`Record::NameTaken`] and [`Record::KeepsBoth`] say.
    Answered {
        path: String,
        /// Keep both files. Otherwise the new one is left out.
        keep_both: bool,
    },
    /// A file found whole at a step's destination, taken as this step's result because
    /// the owner said so. Nothing shows who made it, so undo leaves it.
    Accepted {
        step: usize,
        size: u64,
        fingerprint: Vec<u8>,
    },
    /// Written ahead of the plan of a journal that goes on where `journal` was cut. It
    /// counts from the moment that one says it was [taken over](Record::TakenOver).
    Continues { journal: String },
    /// Written ahead of everything an undo does: this is no job to go on with, it takes
    /// back what `journal` says was done.
    Undoes { journal: String },
    /// The last word of a journal that something else has taken over: the job was gone on
    /// with in `by`, or undone there. It is found behind a torn tail too.
    TakenOver { by: String, undo: bool },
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
    /// Written and flushed before an item is handed to Windows for the Recycle Bin. A
    /// step with this line and none of the next three may be anywhere: at its place, or
    /// in the bin. Recovery looks before anything else happens. `modified` is the file's
    /// date at that moment: work on it before then was the owner's, and no surprise.
    RecycleIntent { step: usize, modified: Option<i64> },
    /// The item is in the bin, under this ticket.
    Recycled {
        step: usize,
        ticket: super::bin::BinTicket,
    },
    /// The item is neither at its place nor in the bin, or nobody could look.
    /// `ended`: whoever had it is certain to do nothing more to it.
    RecycleUnknown {
        step: usize,
        reason: String,
        ended: bool,
    },
    /// An undo took the item with this ticket out of the bin and put it back.
    Restored { ticket: super::bin::BinTicket },
    /// Last line. `completed` is true only when every planned step finished.
    Done { completed: bool },
}

impl Record {
    /// Records whose loss costs a question and never a file: they reach the journal at
    /// once, and the device with the next flush. Everything destructive flushes first.
    fn batchable(&self) -> bool {
        matches!(
            self,
            Record::DestIdentity { .. }
                | Record::Copied { .. }
                | Record::Accepted { .. }
                | Record::Verified { .. }
                | Record::FolderMerged { .. }
                | Record::DirTimesApplied { .. }
                | Record::Lost { .. }
                | Record::ItemFailed { .. }
                | Record::RecycleIntent { .. }
                | Record::Recycled { .. }
        )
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
            Record::Moving { .. } => ">",
            Record::Retargeted { .. } => "G",
            Record::FolderCreated { .. } => "F",
            Record::FolderMerged { .. } => "M",
            Record::LeftOut { .. } => "L",
            Record::NameTaken { .. } => "N",
            Record::KeepsBoth => "Q",
            Record::Answered { .. } => "=",
            Record::Accepted { .. } => "A",
            Record::Continues { .. } => "J",
            Record::Undoes { .. } => "B",
            Record::TakenOver { .. } => "W",
            Record::Lost { .. } => "S",
            Record::DirTimesApplied { .. } => "T",
            Record::DirRemoved { .. } => "E",
            Record::Cancelled { .. } => "K",
            Record::ItemFailed { .. } => "!",
            Record::UncertainFile { .. } => "U",
            Record::RecycleIntent { .. } => "O",
            Record::Recycled { .. } => "Y",
            Record::RecycleUnknown { .. } => "?",
            Record::Restored { .. } => "+",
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
        }
        | Record::Accepted {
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
                optional_identity(*identity),
                hex(fingerprint)
            ));
        }
        Record::SourceDeleted { step } => {
            body.push_str(&format!("{{\"step\":{}}}", step));
        }
        Record::Renamed { step, from, to } | Record::Moving { step, from, to } => {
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
        Record::FolderCreated {
            step,
            path,
            identity,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"path\":{},\"identity\":{}}}",
                step,
                json_string(path),
                optional_identity(*identity)
            ));
        }
        Record::NameTaken {
            path,
            identity,
            seen,
        } => {
            let seen =
                seen.map(|(size, modified)| format!(",\"size\":{size},\"modified\":{modified}"));
            body.push_str(&format!(
                "{{\"path\":{},\"identity\":{}{}}}",
                json_string(path),
                optional_identity(*identity),
                seen.unwrap_or_default()
            ));
        }
        Record::KeepsBoth => body.push_str("{}"),
        Record::Answered { path, keep_both } => {
            body.push_str(&format!(
                "{{\"path\":{},\"both\":{keep_both}}}",
                json_string(path)
            ));
        }
        Record::Continues { journal } | Record::Undoes { journal } => {
            body.push_str(&format!("{{\"journal\":{}}}", json_string(journal)));
        }
        Record::TakenOver { by, undo } => {
            body.push_str(&format!("{{\"by\":{},\"undo\":{}}}", json_string(by), undo));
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
        Record::RecycleIntent { step, modified } => {
            body.push_str(&format!("{{\"step\":{step}"));
            if let Some(modified) = modified {
                body.push_str(&format!(",\"modified\":{modified}"));
            }
            body.push('}');
        }
        Record::Recycled { step, ticket } => {
            body.push_str(&format!("{{\"step\":{},{}}}", step, ticket_fields(ticket)?));
        }
        Record::RecycleUnknown {
            step,
            reason,
            ended,
        } => {
            body.push_str(&format!(
                "{{\"step\":{},\"reason\":{},\"ended\":{}}}",
                step,
                json_string(reason),
                ended
            ));
        }
        Record::Restored { ticket } => {
            body.push_str(&format!("{{{}}}", ticket_fields(ticket)?));
        }
        Record::Done { completed } => {
            body.push_str(&format!("{{\"completed\":{}}}", completed));
        }
    }
    Ok(body)
}

fn ticket_fields(ticket: &super::bin::BinTicket) -> Result<String, NameNotRepresentable> {
    Ok(format!(
        "\"identity\":{},\"original\":{},\"payload\":{},\"deleted\":{}",
        identity_json(ticket.identity),
        path_to_json(&ticket.original)?,
        json_string(&ticket.payload),
        ticket
            .deleted
            .map_or_else(|| "null".to_string(), |time| time.to_string())
    ))
}

fn field_ticket(payload: &str) -> Option<super::bin::BinTicket> {
    Some(super::bin::BinTicket {
        identity: field_identity(payload, "identity")?,
        original: field_str(payload, "original")?.into(),
        payload: field_str(payload, "payload")?,
        deleted: match field_raw(payload, "deleted")?.as_str() {
            "null" => None,
            time => Some(time.parse().ok()?),
        },
    })
}

fn optional_identity(identity: Option<FileIdentity>) -> String {
    identity.map_or_else(|| "null".to_string(), identity_json)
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
            // A line that is missing in between is as bad as one that is cut off.
            Ok(entry) if entry.seq == out.len() as u64 + 1 => out.push(entry),
            Ok(_) => {
                end = JournalEnd::TornTail;
                break;
            }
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
    // Without its line end the append was cut short, if only by that. The next line to be
    // written would run on from it.
    let line = line.strip_suffix('\n').ok_or(ParseStop::Torn)?;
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

/// An identity that may be `null`.
fn field_optional_identity(payload: &str, key: &str) -> Option<Option<FileIdentity>> {
    match field_raw(payload, key)?.as_str() {
        "null" => Some(None),
        _ => field_identity(payload, key).map(Some),
    }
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
            identity: field_optional_identity(payload, "identity")?,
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
        ">" => Some(Record::Moving {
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
            identity: field_optional_identity(payload, "identity")?,
        }),
        "N" => Some(Record::NameTaken {
            path: field_str(payload, "path")?,
            identity: field_optional_identity(payload, "identity")?,
            seen: field_u64(payload, "size").zip(field_i64(payload, "modified")),
        }),
        "Q" => Some(Record::KeepsBoth),
        "=" => Some(Record::Answered {
            path: field_str(payload, "path")?,
            keep_both: field_bool(payload, "both")?,
        }),
        "A" => Some(Record::Accepted {
            step: field_usize(payload, "step")?,
            size: field_u64(payload, "size")?,
            fingerprint: unhex(&field_str(payload, "fp")?)?,
        }),
        "J" => Some(Record::Continues {
            journal: field_str(payload, "journal")?,
        }),
        "B" => Some(Record::Undoes {
            journal: field_str(payload, "journal")?,
        }),
        "W" => Some(Record::TakenOver {
            by: field_str(payload, "by")?,
            undo: field_bool(payload, "undo")?,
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
        "O" => Some(Record::RecycleIntent {
            step: field_usize(payload, "step")?,
            modified: field_i64(payload, "modified"),
        }),
        "Y" => Some(Record::Recycled {
            step: field_usize(payload, "step")?,
            ticket: field_ticket(payload)?,
        }),
        "?" => Some(Record::RecycleUnknown {
            step: field_usize(payload, "step")?,
            reason: field_str(payload, "reason")?,
            ended: field_bool(payload, "ended")?,
        }),
        "+" => Some(Record::Restored {
            ticket: field_ticket(payload)?,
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

/// Writes records as checksummed lines through [`Fs`]. A line reaches the file at once, so
/// that a process that dies has said all it did. Pushing it to the device is what costs,
/// and [batchable](Record::batchable) lines share that, up to the next destructive step.
pub struct JournalWriter {
    path: PathBuf,
    next_seq: u64,
    /// Lines written since the last flush.
    unflushed: usize,
    oldest_unflushed: Option<Instant>,
    failed: bool,
    /// The failure hit the batch itself, so what it described may not be durable.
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
            unflushed: 0,
            oldest_unflushed: None,
            failed: false,
            batch_failed: false,
        };
        writer.write_line(fs, &Record::Header { kind })?;
        for record in preface {
            writer.write_line(fs, record)?;
        }
        writer.write_now(
            fs,
            &Record::Plan {
                steps: steps.to_vec(),
            },
        )?;
        Ok(writer)
    }

    /// Append a record. A batchable one waits for the device until the batch is due or
    /// something destructive comes; every other one is durable when this returns.
    pub fn append(&mut self, fs: &mut dyn Fs, record: Record, now: Instant) -> io::Result<()> {
        if !record.batchable() {
            return self.write_now(fs, &record);
        }
        self.write_line(fs, &record)?;
        self.oldest_unflushed.get_or_insert(now);
        if self.unflushed >= BATCH_LINES {
            self.flush(fs)?;
        }
        Ok(())
    }

    /// True once a journal write or flush has failed: the runner checks this
    /// and stops, so no destructive work runs on a dead journal (PLAN §5.4).
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// How many lines a power cut would still take.
    pub fn pending_len(&self) -> usize {
        self.unflushed
    }

    /// Whether completions recorded since the last good flush are lost to a crash. A
    /// later line that failed on its own leaves the batch before it durable.
    pub fn batch_undurable(&self) -> bool {
        self.batch_failed
    }

    /// Flush the batch if BATCH_LINES or BATCH_MILLIS says it is due.
    pub fn flush_if_due(&mut self, fs: &mut dyn Fs, now: Instant) -> io::Result<()> {
        let due = self.unflushed >= BATCH_LINES
            || self.oldest_unflushed.is_some_and(|oldest| {
                now.duration_since(oldest).as_millis() >= u128::from(BATCH_MILLIS)
            });
        if due {
            self.flush(fs)?;
        }
        Ok(())
    }

    /// Push every written line to the device. A failure marks the writer
    /// failed: every later boundary refuses, so a lost line never silently
    /// reappears (PLAN §5.4: a journal failure stops destructive work).
    pub fn flush(&mut self, fs: &mut dyn Fs) -> io::Result<()> {
        if self.unflushed == 0 {
            return Ok(());
        }
        if let Err(error) = fs.journal_flush(&self.path) {
            self.failed = true;
            self.batch_failed = true;
            return Err(error);
        }
        self.all_durable();
        Ok(())
    }

    fn all_durable(&mut self) {
        self.unflushed = 0;
        self.oldest_unflushed = None;
    }

    /// The destructive boundary: write one line and push it, with everything before it,
    /// to the device. A failure here stops destructive work; callers check the result.
    pub fn write_now(&mut self, fs: &mut dyn Fs, record: &Record) -> io::Result<()> {
        self.write_line(fs, record)?;
        self.flush(fs)
    }

    /// Append one line to the file.
    fn write_line(&mut self, fs: &mut dyn Fs, record: &Record) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal previously failed"));
        }
        let line = self.prepare(record)?;
        if let Err(error) = fs.journal_append(&self.path, &line) {
            self.failed = true;
            // The lines before this one are in the file: they may still be saved.
            self.batch_failed = self.unflushed > 0 && fs.journal_flush(&self.path).is_err();
            return Err(error);
        }
        self.unflushed += 1;
        Ok(())
    }

    /// The line for `record`, to be written from inside a copy, where the writer cannot
    /// reach the [`Fs`]. [`Self::line_written`] has to follow. `None` once the journal
    /// has failed.
    pub(super) fn line_for_copy(
        &mut self,
        record: &Record,
        flush: bool,
        now: Instant,
    ) -> Option<JournalLine> {
        if self.failed {
            return None;
        }
        let bytes = self.prepare(record).ok()?;
        self.oldest_unflushed.get_or_insert(now);
        Some(JournalLine {
            path: self.path.clone(),
            bytes,
            flush,
        })
    }

    /// How writing [`Self::line_for_copy`] went.
    pub(super) fn line_written(&mut self, flushed: bool, result: &io::Result<()>) {
        match result {
            Ok(()) if flushed => self.all_durable(),
            Ok(()) => self.unflushed += 1,
            Err(_) => {
                self.failed = true;
                self.batch_failed = self.unflushed > 0;
            }
        }
    }

    fn prepare(&mut self, record: &Record) -> io::Result<Vec<u8>> {
        let line = line_of(self.next_seq, record)?;
        self.next_seq += 1;
        Ok(line)
    }
}

fn line_of(seq: u64, record: &Record) -> io::Result<Vec<u8>> {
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

/// Say in the journal at `path`, which this [`Fs`] has claimed, that `by` has taken it
/// over. Durable when this returns.
pub(super) fn hand_over(fs: &mut dyn Fs, path: &Path, by: &Path, undo: bool) -> io::Result<()> {
    let (entries, end) = read_journal_checked(fs, path)?;
    let by = by.to_str().map(str::to_string).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "journal cannot record a non-UTF-8 name losslessly",
        )
    })?;
    if end != JournalEnd::Complete {
        // End the line the crash cut off, or this one would be part of it. It did not count
        // so far, and must not begin to where nothing but its end was missing.
        fs.journal_append(path, b" cut\n")?;
    }
    let line = line_of(entries.len() as u64 + 1, &Record::TakenOver { by, undo })?;
    fs.journal_append(path, &line)?;
    fs.journal_flush(path)
}

/// Every [`Record::TakenOver`] in the journal at `path` as `(by, undo)`, oldest first,
/// also behind a torn tail.
pub(super) fn takeovers(fs: &mut dyn Fs, path: &Path) -> io::Result<Vec<(PathBuf, bool)>> {
    Ok(fs
        .journal_read(path)?
        .iter()
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter_map(|line| parse_line(line).ok())
        .filter_map(|entry| match entry.record {
            Record::TakenOver { by, undo } => Some((by.into(), undo)),
            _ => None,
        })
        .collect())
}

/// Whether a journal speaks for its job.
pub(super) enum Standing {
    Counts,
    /// It was begun to go on with the job of this journal, which never handed over: that
    /// one still counts.
    NeverTookOver(PathBuf),
    /// So was this one, and the job went on or was undone in another journal since.
    PassedOver {
        by: PathBuf,
        undo: bool,
    },
}

/// Look up whether the journal at `path`, which reads `entries`, ever took over from the
/// one it continues. Only the older journal can say so. One that is gone says nothing
/// against it.
pub(super) fn standing(
    fs: &mut dyn Fs,
    path: &Path,
    entries: &[JournalEntry],
) -> io::Result<Standing> {
    let older = entries.iter().find_map(|entry| match &entry.record {
        Record::Continues { journal } => Some(PathBuf::from(journal)),
        _ => None,
    });
    let Some(older) = older else {
        return Ok(Standing::Counts);
    };
    let mut handed_over = match takeovers(fs, &older) {
        Ok(handed_over) => handed_over,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Standing::Counts),
        Err(error) => return Err(error),
    };
    for (by, _) in &handed_over {
        // The caller may spell the path another way than the run that wrote it down.
        if by == path
            || matches!(
                (fs.final_path(by), fs.final_path(path)),
                (Ok(by), Ok(path)) if by == path
            )
        {
            return Ok(Standing::Counts);
        }
    }
    Ok(match handed_over.pop() {
        Some((by, undo)) => Standing::PassedOver { by, undo },
        None => Standing::NeverTookOver(older),
    })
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
