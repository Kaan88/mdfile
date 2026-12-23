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
//! included), New folder and Delete to the Recycle Bin ([`recycle`]), with undo running the journal backwards. Every
//! transition is journalled; what ordinary copies say is flushed in batches; nothing
//! destructive runs before the journal is flushed; a journal failure stops
//! destructive work.
//!
//! What this slice does **not** cover yet, recorded honestly: the replace flow
//! (unique temporary name, private backup, recycle afterwards — a conflict
//! decision of Replace is refused rather than improvised), permanent delete, pause and resume, the parallel device budgets and the queue. Crash
//! recovery (the §5.4 reconciliation table, `Engine::resume`) is covered by
//! [`recover`] on the fake; the real-filesystem acceptance and gate 18 (unusual UTF-16 names) are later slices.

pub mod bin;
pub mod fake;
pub mod fs;
pub mod journal;
pub mod plan;
pub mod recover;
pub mod recycle;
pub mod replace;
pub mod run;
pub mod undo;

#[cfg(test)]
mod tests;

pub use bin::{Bin, BinFault, BinRoom, BinState, BinTicket, MAX_BATCH, RecycleItem, Recycled};
pub use fake::{BinTrouble, FakeFs, Unplugged};
pub use fs::{
    Attrs, ContentFingerprint, CopyProgress, DirEntry, FAT32, FileIdentity, FileInfo, Flow, Fs,
    Hold, JournalLine, NTFS, OPAQUE_SHARE, Reparse, SMB_SHARE, Times, VolumeCaps, VolumeId,
    VolumeInfo,
};
pub use journal::{BATCH_LINES, BATCH_MILLIS, FORMAT_VERSION, Record, read_journal};
pub use plan::{
    Conflict, ConflictChoice, Decisions, Loss, MAX_NAME_CHARS, NotRecyclable, Plan, PlanError,
    Planner, Refusal, RefusedItem, Replaced, Request, Step, retarget_from,
};
pub use recover::{
    DeleteIntentRecord, Reconciliation, RecoverError, StepReconciliation, StepState, StepVerdict,
    reconcile,
};
pub use run::{Backup, Engine, JobControl, Outcome, RunError};
pub use undo::{ItemOutcome, UndoError, UndoOutcome, undo};

/// The operation kinds the engine runs. An undo journal carries the kind of the
/// operation it undoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Rename,
    NewFolder,
    /// Delete to the Recycle Bin.
    Recycle,
}

impl OpKind {
    /// The journal header's tag for this kind.
    pub fn tag(self) -> &'static str {
        match self {
            OpKind::Copy => "copy",
            OpKind::Move => "move",
            OpKind::Rename => "rename",
            OpKind::NewFolder => "new-folder",
            OpKind::Recycle => "recycle",
        }
    }

    /// Parse a journal header's tag.
    pub fn from_tag(tag: &str) -> Option<OpKind> {
        match tag {
            "copy" => Some(OpKind::Copy),
            "move" => Some(OpKind::Move),
            "rename" => Some(OpKind::Rename),
            "new-folder" => Some(OpKind::NewFolder),
            "recycle" => Some(OpKind::Recycle),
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
            OpKind::Recycle => "delete to the Recycle Bin",
        }
    }
}
