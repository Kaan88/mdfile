//! The F3 operation engine's core, on the fake file system (PLAN §5.4, M3's first
//! deliverable: "F3 in full on the fake file system, then the real one").
//!
//! The engine is headless like the rest of this crate: no `unsafe`, no Windows
//! types, no system clock — every run is driven by explicit `Instant` arguments.
//! Every disk call sits behind [`fs::Fs`]; [`fake::FakeFs`] is the implementation
//! that can fail at any step, and the invariant suite in `tests.rs` fails the
//! n-th call for every n and asserts PLAN §5.4's invariants. The Windows
//! adapter (`CopyFile2`, holds, `FlushFileBuffers`) is `mdfile_win::ops`; PLAN §6
//! item 11 places the finished engine in the toolkit, the way `treelist` moved
//! once stable.
//!
//! What this slice covers: plan → ask (decisions) → run for Copy, Move
//! (same-volume renames and the verified cross-volume flow), Rename (case-only
//! included) and New folder, with undo running the journal backwards. Every
//! transition is journalled; what ordinary copies say is flushed in batches; nothing
//! destructive runs before the journal is flushed; a journal failure stops
//! destructive work.
//!
//! What this slice does **not** cover yet, recorded honestly: the replace flow
//! (unique temporary name, private backup, recycle afterwards — a conflict
//! decision of Replace is refused rather than improvised), the Recycle Bin and
//! its durable tickets (Windows' engine through the helper, PLAN §5.4), permanent
//! delete, pause and resume, the parallel device budgets and the queue. Crash
//! recovery (the §5.4 reconciliation table, `Engine::resume`) is covered by
//! [`recover`] on the fake; the real-filesystem acceptance and gates 18 (unusual UTF-16 names) and 26–29 (bin) are later slices.

pub mod fake;
pub mod fs;
pub mod journal;
pub mod plan;
pub mod recover;
pub mod run;
pub mod undo;

#[cfg(test)]
mod tests;

pub use fake::FakeFs;
pub use fs::{
    Attrs, ContentFingerprint, CopyProgress, DirEntry, FAT32, FileIdentity, FileInfo, Flow, Fs,
    Hold, JournalLine, NTFS, OPAQUE_SHARE, Reparse, SMB_SHARE, Times, VolumeCaps, VolumeId,
    VolumeInfo,
};
pub use journal::{BATCH_LINES, BATCH_MILLIS, FORMAT_VERSION, Record, read_journal};
pub use plan::{
    Conflict, ConflictChoice, Decisions, Loss, MAX_NAME_CHARS, Plan, PlanError, Planner, Refusal,
    RefusedItem, Request, Step, retarget_from,
};
pub use recover::{
    DeleteIntentRecord, Reconciliation, RecoverError, StepReconciliation, StepState, StepVerdict,
    reconcile,
};
pub use run::{Engine, JobControl, Outcome, RunError};
pub use undo::{ItemOutcome, UndoError, UndoOutcome, undo};

/// The operation kinds the engine runs. An undo journal carries the kind of the
/// operation it undoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Rename,
    NewFolder,
}

impl OpKind {
    /// The journal header's tag for this kind.
    pub fn tag(self) -> &'static str {
        match self {
            OpKind::Copy => "copy",
            OpKind::Move => "move",
            OpKind::Rename => "rename",
            OpKind::NewFolder => "new-folder",
        }
    }

    /// Parse a journal header's tag.
    pub fn from_tag(tag: &str) -> Option<OpKind> {
        match tag {
            "copy" => Some(OpKind::Copy),
            "move" => Some(OpKind::Move),
            "rename" => Some(OpKind::Rename),
            "new-folder" => Some(OpKind::NewFolder),
            _ => None,
        }
    }

    /// Plain words for status lines and reports.
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Copy => "copy",
            OpKind::Move => "move",
            OpKind::Rename => "rename",
            OpKind::NewFolder => "new folder",
        }
    }
}
