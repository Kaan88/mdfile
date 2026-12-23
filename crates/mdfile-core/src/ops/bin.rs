//! The Recycle Bin behind a trait, like every other disk call (PLAN §5.4, "The bin:
//! Windows' engine"). The real one asks Windows through a helper process
//! (`mdfile_win::ops`), the fake one is part of [`FakeFs`](super::fake::FakeFs).
//!
//! What an implementation may claim is narrow on purpose. "Recycled" always comes with a
//! [`BinTicket`], and only after the item was seen in the bin under that name. Everything
//! that is not so clear is [`Recycled::Unknown`] or [`BinFault::Unknown`], and the engine
//! then looks for the item itself ([`Bin::find_recycled`]) before it says anything.

use super::fs::{FileIdentity, Fs, VolumeId};
use std::io;
use std::path::{Path, PathBuf};

/// The most items one call may send: small batches until Windows' callbacks are proven at
/// scale (PLAN §5.4).
pub const MAX_BATCH: usize = 16;

/// Which item of the bin is meant, and where it came from. Durable: the journal keeps it,
/// and a restore takes this item or none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinTicket {
    /// The item itself, its volume included. Moving into the bin does not change it, so
    /// it tells this item from any other that gets the same name later.
    pub identity: FileIdentity,
    /// Where it was. Links and `subst` drives are already resolved in it.
    pub original: PathBuf,
    /// Its name in the bin (`$R…`).
    pub payload: String,
    /// When the bin's own record says it was deleted, in the bin's units. `None` when the
    /// bin has no readable record of it.
    pub deleted: Option<i64>,
}

/// One item to send to the bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycleItem {
    pub path: PathBuf,
    /// What stood at `path` when the engine last looked. Anything else is refused.
    pub identity: FileIdentity,
}

/// What became of one item of a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recycled {
    /// It is in the bin: seen there under the ticket's name, with the item's identity.
    Done(BinTicket),
    /// It was not taken, with the reason. The engine still checks that it is there.
    Refused(String),
    /// It was stopped before Windows was let at it, with the reason. If it is not at its
    /// place, somebody else moved it, and the bin has nothing to do with that.
    Stopped(String),
    /// The batch ended before its turn. Windows was not let at it either.
    NotReached,
    /// It may be gone, and nothing says where to.
    Unknown(String),
    /// The others of the batch have their answers, and for this one none came. `ended` is
    /// that of [`BinFault::Unknown`]. Nothing more is sent after it.
    NoAnswer { reason: String, ended: bool },
}

/// Why a whole batch has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BinFault {
    /// Nothing was sent.
    NotSent(String),
    /// It was sent and no answer came. `ended`: whoever worked on it is known to have
    /// stopped, so what the disk shows now is final.
    Unknown { reason: String, ended: bool },
}

/// How much a volume's bin takes. The sizes are estimates: other programs fill the bin
/// too, and Windows has the last word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinRoom {
    pub volume: VolumeId,
    pub state: BinState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinState {
    Open {
        /// The most the bin holds, in bytes.
        capacity: u64,
        /// What it holds now.
        held: u64,
    },
    /// Turned off for this volume: deleting there is permanent.
    Off,
    /// This kind of volume has no bin (a network share, a USB stick).
    Missing,
}

/// The Recycle Bin of the volumes an [`Fs`] reaches; see [`Fs::bin`].
pub trait Bin: Fs {
    /// The bin that `path`'s volume has. An error means that the settings or the
    /// contents could not be read; nothing is sent to such a bin.
    fn bin_room(&mut self, path: &Path) -> io::Result<BinRoom>;

    /// Send up to [`MAX_BATCH`] items of one volume, in order, with one result each. The
    /// first one that fails, or that leaves no item in the bin, ends the batch as far as
    /// Windows heeds that. Nothing is ever deleted for good on purpose: right before each
    /// item its identity, its size and the bin's room are looked at once more.
    ///
    /// `go_on` is asked now and then. Once it says no, the items whose turn has not come
    /// are [`Recycled::NotReached`]; the one Windows is at is finished.
    fn recycle(
        &mut self,
        items: &[RecycleItem],
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Recycled>, BinFault>;

    /// Look through the bin for an item that was sent and never heard of again: the one
    /// with this identity that the bin says came from this path. Read-only. An error when
    /// the volume at that path is not there or is not the item's own.
    fn find_recycled(&mut self, item: &RecycleItem) -> io::Result<Option<BinTicket>>;

    /// Whether the bin still holds exactly the item the ticket names. An error as above.
    fn in_bin(&mut self, ticket: &BinTicket) -> io::Result<bool>;

    /// Move exactly the item the ticket names to `to`, on the same volume. `AlreadyExists`
    /// when anything has that name, `NotFound` when the bin no longer holds the item.
    /// The folder of `to` must be there.
    fn restore(&mut self, ticket: &BinTicket, to: &Path) -> io::Result<()>;

    /// Remove the bin's own record of an item that was restored. Only that record, and
    /// only while its item is gone from the bin; one that is missing already is fine.
    fn clear_record(&mut self, ticket: &BinTicket) -> io::Result<()>;
}
