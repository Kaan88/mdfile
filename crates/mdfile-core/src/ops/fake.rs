//! The in-memory fake file system the operation engine runs on (PLAN §5.4: "every
//! disk call behind a trait, the real disk as one implementation and a fake that
//! can fail at any step as the other").
//!
//! [`FakeFs`] is exhaustive-failure-injectable: the invariant suite fails the
//! n-th [`Fs`] call for every n ([`FakeFs::fail_at`]) and drops power at the n-th
//! call ([`FakeFs::crash_at`]), then asserts the invariants against
//! [`FakeFs::tree`]. Fixture builders ([`FakeFs::write_file`] and friends) build
//! the starting tree directly and never advance the call counter; every fallible
//! trait call counts and fires its fault before mutating anything. The one
//! infallible trait call, [`Fs::release_hold`], neither counts nor fires.
//! Volumes are keyed by root; a path belongs to the volume of its first
//! component. Each volume assigns [`FileIdentity`]s from its own counter
//! starting at 1, never reused. Entries live in one `BTreeMap` keyed by the
//! normalized path (components joined with `/`, stored casing), so children
//! enumerate sorted by name; on a volume with `case_sensitive_dirs == false`
//! lookups match names case-insensitively (the NTFS default) and the
//! stored casing is preserved, on sensitive volumes only exact names match.
//! Journal stores live outside the tree, keyed by path in their own map.
//!
//! # The crash model, and what it honestly does not model
//!
//! [`FakeFs::crash`] models power loss as data-content loss only: visible
//! content collapses to its durable snapshot ([`Fs::flush`]), never flushed
//! means empty; a named stream keeps its name but collapses to empty unless a
//! flush happened after the stream was added (streams never change once created,
//! so truncating to the flushed length is exact). Journal pending buffers are
//! lost and durable lines survive; holds and journal locks die with the process,
//! so a journal re-opens after a crash. Times, attributes, reparse tags and the
//! tree survive as they were — the fake's mutation calls write metadata straight
//! through, so it models lost cached data, not lost metadata; recorded as a
//! simplification. Free space is derived (see [`FakeFs::mount`]), so its
//! recomputation from the surviving durable content falls out by construction.
//! The crash also STOPS the process: from the crashed call on, every later
//! trait call fails at the door, so the engine under test ends its run the
//! way a real power cut ends it — no further journal lines, no further
//! deletions. (Earlier revisions let the run continue past the collapse,
//! which quietly wrote post-crash records no real crash would produce;
//! recorded here because several older tests were built on that shape.)
//!
//! Which names the crash finds is another matter. By default every rename, creation and
//! removal has reached the device. [`FakeFs::lose_renames`] takes that away: each volume then
//! keeps its own order, as NTFS does with its log, and a crash takes back the renames it had
//! not written yet, newest first, with everything that happened on that volume after the
//! first one taken back. A flush of an entry writes all of its volume up to the last thing
//! done to that entry, and [`Fs::rename_durably`] all up to itself, unless
//! [`LostRenames::even_durable`] says that the drive does not heed that. Volumes know nothing of
//! each other: a journal line, or a deletion on another drive, stays.
//!
//! [`FakeFs::kill_at`] ends the process without cutting the power: everything
//! written stays visible, and so do journal lines appended but never flushed, yet
//! none of it is durable. A later [`FakeFs::crash`] still takes it away, which is how
//! the suites tell a flushed copy from one that only looked finished.
//!
//! The Recycle Bin ([`Bin`]) is a folder of its volume, `$Recycle.Bin`, as on Windows:
//! an item in it is a `$R…` entry with a `$I…` file beside it that names where it came
//! from. A volume has one only after [`FakeFs::add_bin`]. [`FakeFs::bin_does`] makes
//! Windows misbehave for one item. A process that dies halfway through a batch
//! ([`FakeFs::kill_mid_copy_at`]) has moved the first half of it.
//!
//! Determinism: `BTreeMap` everywhere and never a `HashMap`, no threads, no real
//! clock. Fixture entries created without an explicit time get
//! `Times { created: 1000, modified: 1000 }`. What the operation itself creates, and
//! what a fixture edits, is dated by a counter that only moves forward; and as on
//! NTFS, a folder's modified date moves whenever an entry in it appears, disappears
//! or is renamed. Names are UTF-8 text, with the
//! same honest gap the journal module records.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use super::bin::{Bin, BinFault, BinRoom, BinState, BinTicket, RecycleItem, Recycled};
use super::fs::{
    Attrs, ContentFingerprint, CopyProgress, DirEntry, FileIdentity, FileInfo, Flow, Fs, Hold,
    JournalLine, Patience, Reparse, Times, VolumeCaps, VolumeId, VolumeInfo,
};

/// The chunk size of one copy progress step, exactly as the spec fixes it.
const CHUNK: usize = 65536;

/// Where the fake's own dates begin, far above every date a fixture sets: from here
/// on a date means "when the operation touched it".
pub const CLOCK_START: i64 = 1_000_000;

/// Times given to every entry the fake creates without an explicit time.
const DEFAULT_TIMES: Times = Times {
    created: 1000,
    modified: 1000,
};

/// One entry in the fake's tree. A directory carries no content: its content
/// fields stay empty and its `attrs` always carry [`Attrs::DIRECTORY`].
#[derive(Clone, Debug)]
struct Node {
    is_dir: bool,
    identity: FileIdentity,
    times: Times,
    attrs: Attrs,
    reparse: Option<Reparse>,
    /// Where a link leads, as a normalized path; see [`FakeFs::set_link`].
    link_target: Option<String>,
    content: Vec<u8>,
    durable: Option<Vec<u8>>,
    /// Named streams, sorted by name; visible-only like the primary stream.
    streams: Vec<(String, Vec<u8>)>,
    /// The flush snapshot of the streams.
    durable_streams: Option<Vec<(String, Vec<u8>)>>,
}

impl Node {
    /// A fresh directory: default times, the `DIRECTORY` bit, no reparse tag.
    fn dir(identity: FileIdentity) -> Node {
        Node {
            is_dir: true,
            identity,
            times: DEFAULT_TIMES,
            attrs: Attrs::DIRECTORY,
            reparse: None,
            link_target: None,
            content: Vec::new(),
            durable: None,
            streams: Vec::new(),
            durable_streams: None,
        }
    }
    /// A fresh file: no streams, no reparse tag, nothing durable beyond `durable`.
    fn file(
        identity: FileIdentity,
        content: Vec<u8>,
        durable: Option<Vec<u8>>,
        times: Times,
        attrs: Attrs,
    ) -> Node {
        Node {
            is_dir: false,
            identity,
            times,
            attrs,
            reparse: None,
            link_target: None,
            content,
            durable,
            streams: Vec::new(),
            durable_streams: None,
        }
    }
}

/// One mounted volume; `base_free` is the free space of the empty volume.
#[derive(Clone, Debug)]
struct Volume {
    id: VolumeId,
    caps: VolumeCaps,
    base_free: u64,
    next_file: u128,
}

/// One active hold: an open handle on one entry.
#[derive(Clone, Debug)]
struct Held {
    id: u64,
    identity: FileIdentity,
    /// The entry the hold was opened through: deleting through a handle takes that
    /// name away, not another hard link's.
    key: String,
    /// Opened by [`Fs::hold_to_read`]: nobody gets to delete the file meanwhile.
    to_read: bool,
}

/// One journal store: the per-path state behind the journal trait calls.
#[derive(Clone, Debug, Default)]
struct JournalStore {
    locked: bool,
    /// Taken over from an earlier run by [`Fs::journal_claim`].
    claimed: bool,
    /// Another process owns it; see [`FakeFs::journal_owned_elsewhere`].
    elsewhere: bool,
    pending: Vec<Vec<u8>>,
    durable: Vec<Vec<u8>>,
}

/// The one-shot fault an arm holds; only one arm is active at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    /// The counted call fails before mutating anything.
    Fail(usize),
    /// The counted call executes, then [`FakeFs::crash`] runs.
    Crash(usize),
    /// The counted call executes, then the process dies: see [`FakeFs::kill_at`].
    Kill(usize),
    /// The same, with a copy stopped halfway through its content.
    KillMidCopy(usize),
}

/// A one-shot mid-run mutation: at the counted call, after the call has
/// completed (either result), the closure runs against the fake. This is how
/// the acceptance scenarios that need the world to move mid-operation are
/// driven — a source replaced while its move is in flight, a destination
/// occupant appearing between the check and the write — without threads.
struct Mutation {
    at_call: usize,
    apply: Box<dyn FnOnce(&mut FakeFs)>,
}

/// The bin of one volume.
#[derive(Clone, Copy, Debug)]
struct FakeBin {
    capacity: u64,
    on: bool,
}

/// The renames a power cut takes back; see [`FakeFs::lose_renames`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LostRenames {
    /// How many on each volume, from the newest back.
    pub newest: usize,
    /// Those of [`Fs::rename_durably`] as well, on a drive that only says it has written
    /// them. A flush it does heed.
    pub even_durable: bool,
}

/// A rename that its volume has not written yet.
struct Unwritten {
    root: String,
    /// What was renamed.
    entry: FileIdentity,
    /// The volume as it was before.
    before: BTreeMap<String, Node>,
}

/// A drive that [`FakeFs::unplug`] took away.
#[derive(Debug)]
pub struct Unplugged {
    root: String,
    volume: Volume,
    nodes: Vec<(String, Node)>,
    bin: Option<FakeBin>,
}

/// How Windows misbehaves with one item sent to the bin; see [`FakeFs::bin_does`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinTrouble {
    /// It says no, and the item stays.
    Refuses,
    /// It deletes the item for good and names nothing in the bin. The helper stops the
    /// batch there, and Windows heeds that.
    Destroys,
    /// The same, and Windows does not heed it: the rest of the batch goes that way too.
    DestroysTheRest,
    /// Right before its turn somebody renames the item, and the helper stops it.
    FindsItRenamed,
    /// It says no and is asked again, and that time no answer comes. `ended`: the helper is
    /// known to be gone, and the item is in the bin. Otherwise the item stays for now.
    FallsSilent { ended: bool },
    /// It moves the item and says that it failed.
    LiesAboutFailing,
    /// It moves the item and says that it never got to it.
    LiesAboutNotStarting,
    /// The helper stops answering before it touches the item, and is ended.
    HangsBefore,
    /// The helper stops answering once the item is in the bin, and is ended.
    HangsAfter,
    /// The helper stops answering and cannot be ended: it moves the item only later, with
    /// [`FakeFs::late_recycle`].
    Lingers,
}

/// One entry of [`FakeFs::tree`], in path-sorted order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePathInfo {
    pub path: String,
    pub is_dir: bool,
    /// Primary stream bytes (0 for directories).
    pub size: u64,
    /// `None` on volumes whose identities cannot be compared.
    pub identity: Option<FileIdentity>,
    pub times: Times,
    pub attrs: Attrs,
    pub reparse: Option<Reparse>,
    pub stream_count: usize,
}

/// The in-memory fake file system behind the engine's invariant suite.
pub struct FakeFs {
    journals: BTreeMap<String, JournalStore>,
    /// Normalized path (components joined with `/`) to entry.
    nodes: BTreeMap<String, Node>,
    /// Volume root (first component) to volume state.
    volumes: BTreeMap<String, Volume>,
    /// Every active hold; duplicates are allowed (separate opens).
    holds: Vec<Held>,
    next_hold: u64,
    /// The modified date the next change gets; see the module documentation.
    clock: i64,
    calls: usize,
    journal_flushes: usize,
    /// See [`FakeFs::fail_copy_line`].
    fail_copy_line: bool,
    /// See [`FakeFs::leave_copies_unnamed`].
    copies_unnamed: bool,
    /// See [`FakeFs::open_elsewhere`].
    open_elsewhere: BTreeSet<String>,
    /// See [`FakeFs::read_elsewhere`].
    read_elsewhere: BTreeSet<String>,
    /// The call numbers at which `remove_via` ran, so tests can locate the
    /// destructive boundary of a run.
    remove_via_calls: Vec<usize>,
    /// The call numbers of fixture writes a HOLD blocked (the real
    /// `FILE_SHARE_READ` handle would refuse them). Tests use this to tell a
    /// blocked mutation from one the operation saw.
    blocked_writes: Vec<usize>,
    arm: Option<Arm>,
    mutation: Option<Mutation>,
    /// Set by [`FakeFs::crash`]: the process is dead, and every later call
    /// fails at the door — a surviving caller's loop ends the way a real
    /// crash ends a run, instead of carrying on past the power cut.
    crashed: bool,
    /// See [`FakeFs::lose_renames`].
    lose_renames: Option<LostRenames>,
    /// Only kept while that is set, in the order they happened.
    unwritten: Vec<Unwritten>,
    patient_renames: usize,
    /// See [`FakeFs::lose_attrs_on_copy`].
    lost_on_copy: BTreeMap<String, Attrs>,
    /// See [`FakeFs::report_loss_on_copy`].
    loss_on_copy: BTreeMap<String, String>,
    /// See [`FakeFs::lose_creation_on_copy`].
    created_anew: BTreeSet<String>,
    /// See [`FakeFs::set_approximate_name`].
    approximate: BTreeSet<String>,
    /// See [`FakeFs::takes_on_disk`].
    on_disk: BTreeMap<String, u64>,
    /// Set while a call armed with [`FakeFs::kill_mid_copy_at`] runs.
    cut_copy: bool,
    /// The volumes with a Recycle Bin, by root.
    bins: BTreeMap<String, FakeBin>,
    /// See [`FakeFs::bin_does`].
    bin_trouble: BTreeMap<String, BinTrouble>,
    next_payload: usize,
    /// How many items each call to the bin carried.
    batches: Vec<usize>,
    next_volume_id: u64,
}

impl Default for FakeFs {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeFs {
    /// An empty fake: no volumes, no entries, no journals, no holds, no arms.
    pub fn new() -> Self {
        Self {
            journals: BTreeMap::new(),
            nodes: BTreeMap::new(),
            volumes: BTreeMap::new(),
            holds: Vec::new(),
            next_hold: 1,
            clock: CLOCK_START,
            calls: 0,
            remove_via_calls: Vec::new(),
            blocked_writes: Vec::new(),
            arm: None,
            mutation: None,
            lost_on_copy: BTreeMap::new(),
            loss_on_copy: BTreeMap::new(),
            created_anew: BTreeSet::new(),
            journal_flushes: 0,
            fail_copy_line: false,
            copies_unnamed: false,
            open_elsewhere: BTreeSet::new(),
            read_elsewhere: BTreeSet::new(),
            approximate: BTreeSet::new(),
            on_disk: BTreeMap::new(),
            cut_copy: false,
            bins: BTreeMap::new(),
            bin_trouble: BTreeMap::new(),
            next_payload: 1,
            batches: Vec::new(),
            crashed: false,
            lose_renames: None,
            unwritten: Vec::new(),
            patient_renames: 0,
            next_volume_id: 1,
        }
    }
    // ---- mounting and fixtures (bypass the trait and the call counter) ----
    /// Mount a volume at `root` (for example `"C:"`); paths whose first component
    /// is `root` belong to it. The [`VolumeId`] comes from a deterministic
    /// per-mount counter (1, 2, ...); the root directory is created as a fixture
    /// entry. `free_bytes` is the free space of the *empty* volume; current free
    /// space is that base minus every content byte in the tree, so copies
    /// decrement, deletes restore, crashes recompute. Panics on fixture misuse.
    pub fn mount(&mut self, root: &str, caps: VolumeCaps, free_bytes: u64) {
        let norm = normalize(Path::new(root))
            .unwrap_or_else(|| panic!("fake fixture: unusable mount root {root:?}"));
        if self.volumes.contains_key(&norm) {
            panic!("fake fixture: volume {norm} is already mounted");
        }
        let id = VolumeId(self.next_volume_id);
        self.next_volume_id += 1;
        self.volumes.insert(
            norm.clone(),
            Volume {
                id,
                caps,
                base_free: free_bytes,
                next_file: 0,
            },
        );
        let identity = self.alloc_identity(&norm);
        self.nodes.insert(norm.clone(), Node::dir(identity));
    }
    /// Create one directory; the parent must exist (panics on fixture misuse).
    pub fn create_dir(&mut self, path: &str) {
        let norm = fixture_norm(path);
        let (parent, name) = split_last(&norm)
            .unwrap_or_else(|| panic!("fake fixture: cannot create the volume root {path:?}"));
        let parent_key = self
            .resolve_norm(parent)
            .unwrap_or_else(|| panic!("fake fixture: parent of {path:?} is missing"));
        if !self.nodes.get(&parent_key).is_some_and(|n| n.is_dir) {
            panic!("fake fixture: parent of {path:?} is not a directory");
        }
        if let Some(existing) = self.child_key(&parent_key, name) {
            panic!("fake fixture: {path:?} already exists as {existing}");
        }
        self.insert_dir(&parent_key, name);
    }
    /// Create `path` and every missing directory above it (panics on misuse).
    pub fn create_dir_all(&mut self, path: &str) {
        let norm = fixture_norm(path);
        let (root, rest) = split_root(&norm);
        if !self.volumes.contains_key(root) {
            panic!("fake fixture: no volume is mounted at {root}");
        }
        let mut cur = root.to_string();
        for name in rest.split('/').filter(|n| !n.is_empty()) {
            match self.child_key(&cur, name) {
                Some(existing) => {
                    if !self.nodes.get(&existing).is_some_and(|n| n.is_dir) {
                        panic!("fake fixture: {path:?} runs through the file {existing}");
                    }
                    cur = existing;
                }
                None => cur = self.insert_dir(&cur, name),
            }
        }
    }
    /// Create a file with `contents`, durably (the snapshot is taken at once);
    /// parents are created as needed, times are [`DEFAULT_TIMES`]. Panics on an
    /// occupied name.
    pub fn write_file(&mut self, path: &str, contents: Vec<u8>) {
        let norm = fixture_norm(path);
        let (parent, name) = split_last(&norm)
            .unwrap_or_else(|| panic!("fake fixture: cannot write the volume root {path:?}"));
        self.create_dir_all(parent);
        let parent_key = self
            .resolve_norm(parent)
            .expect("fake fixture: parent vanished");
        if let Some(existing) = self.child_key(&parent_key, name) {
            panic!("fake fixture: {path:?} already exists as {existing}");
        }
        let identity = self.alloc_identity(volume_of_key(&parent_key));
        let node = Node::file(
            identity,
            contents.clone(),
            Some(contents),
            DEFAULT_TIMES,
            Attrs::default(),
        );
        self.nodes.insert(format!("{parent_key}/{name}"), node);
    }
    /// Replace a file's content, keeping its identity and moving its modified date;
    /// the new content is durable. A path that no longer exists (the operation already deleted
    /// it) is left alone. Panics on a directory.
    pub fn overwrite_file(&mut self, path: &str, contents: Vec<u8>) {
        let Some(key) = self.resolve_norm(&fixture_norm(path)) else {
            return;
        };
        let node = self.nodes.get_mut(&key).expect("fake fixture: vanished");
        if node.is_dir {
            panic!("fake fixture: {path:?} is a directory");
        }
        if self.holds.iter().any(|h| h.identity == node.identity) {
            // The hold shares read only: the real handle refuses the write
            // (PLAN §5.4), so the fixture records the block and does nothing.
            self.blocked_writes.push(self.calls);
            return;
        }
        node.content = contents.clone();
        node.durable = Some(contents);
        self.clock += 10;
        node.times.modified = self.clock;
    }
    /// Set an entry's times (file or directory); panics when unresolvable.
    pub fn set_times(&mut self, path: &str, times: Times) {
        let node = self
            .nodes
            .get_mut(&self.fixture_key(path))
            .unwrap_or_else(|| panic!("fake fixture: {path:?} vanished"));
        node.times = times;
    }
    /// Set attributes wholesale; directories keep the [`Attrs::DIRECTORY`] bit.
    pub fn set_attrs(&mut self, path: &str, attrs: Attrs) {
        let node = self
            .nodes
            .get_mut(&self.fixture_key(path))
            .unwrap_or_else(|| panic!("fake fixture: {path:?} vanished"));
        node.attrs = attrs.union(if node.is_dir {
            Attrs::DIRECTORY
        } else {
            Attrs::default()
        });
    }
    /// Mark an entry as a reparse point (replaces any prior tag).
    pub fn set_reparse(&mut self, path: &str, reparse: Reparse) {
        let node = self
            .nodes
            .get_mut(&self.fixture_key(path))
            .unwrap_or_else(|| panic!("fake fixture: {path:?} vanished"));
        node.reparse = Some(reparse);
    }
    /// Create a directory link (a junction, say) at `path` leading to `target`: a
    /// path that goes on past it lands in the target, and so do `read_dir`'s and
    /// `volume`'s final component on a real system. `stat` answers for the link.
    pub fn set_link(&mut self, path: &str, reparse: Reparse, target: &str) {
        self.create_dir(path);
        let key = self.fixture_key(path);
        let node = self.nodes.get_mut(&key).expect("fake fixture: vanished");
        node.reparse = Some(reparse);
        node.link_target = Some(fixture_norm(target));
    }
    /// Exchange the folder at `path`, with all it holds, for a junction to `target`.
    pub fn link_over(&mut self, path: &str, target: &str) {
        self.reidentity_dir(path);
        let key = self.fixture_key(path);
        let node = self.nodes.get_mut(&key).expect("fake fixture: vanished");
        node.reparse = Some(Reparse::Junction);
        node.link_target = Some(fixture_norm(target));
    }
    /// Give `path` a second name, `link`: another hard link to the same file.
    /// The fake stores the entries apart, so later writes to one do not show in the
    /// other; the engine only ever sees that both carry one identity.
    pub fn hard_link(&mut self, path: &str, link: &str) {
        let node = self.nodes[&self.fixture_key(path)].clone();
        let norm = fixture_norm(link);
        let (parent, name) = split_last(&norm).expect("fake fixture: unusable link");
        let parent_key = self.fixture_key(parent);
        self.nodes.insert(format!("{parent_key}/{name}"), node);
    }
    /// Make copies onto the volume at `root` arrive without `attrs`, and folders there
    /// take on their dates and attributes without them, as a share does that has nowhere
    /// to keep them. Nobody says so.
    pub fn lose_attrs_on_copy(&mut self, root: &str, attrs: Attrs) {
        self.lost_on_copy.insert(fixture_norm(root), attrs);
    }
    /// Make every finished copy onto the volume at `root` report `what` as lost.
    pub fn report_loss_on_copy(&mut self, root: &str, what: &str) {
        self.loss_on_copy
            .insert(fixture_norm(root), what.to_string());
    }
    /// Make copies onto the volume at `root` arrive with a creation date of their own
    /// and nobody saying so, as a share does that ignores the date it is given. Its
    /// folders keep theirs too.
    pub fn lose_creation_on_copy(&mut self, root: &str) {
        self.created_anew.insert(fixture_norm(root));
    }
    /// Make `read_dir` say that `path`'s real name only resembles the one it gives.
    pub fn set_approximate_name(&mut self, path: &str) {
        let key = self.fixture_key(path);
        self.approximate.insert(key);
    }
    /// Make a listing say that a file takes up this much on the disk.
    pub fn takes_on_disk(&mut self, path: &str, bytes: u64) {
        let key = self.fixture_key(path);
        self.on_disk.insert(key, bytes);
    }
    /// Make copies end without having said which file they wrote to.
    pub fn leave_copies_unnamed(&mut self) {
        self.copies_unnamed = true;
    }
    /// Let another, living process own the journal at `path`.
    pub fn journal_owned_elsewhere(&mut self, path: &str, owned: bool) {
        self.journals
            .get_mut(&fixture_norm(path))
            .unwrap_or_else(|| panic!("fake fixture: no journal at {path:?}"))
            .elsewhere = owned;
    }
    /// Add one named stream to a file or folder; panics when the volume cannot hold named streams, or the stream name already exists.
    pub fn add_stream(&mut self, path: &str, name: &str, bytes: Vec<u8>) {
        let key = self.fixture_key(path);
        let named_streams_ok = self.caps_of_key(&key).named_streams;
        let node = self
            .nodes
            .get_mut(&key)
            .unwrap_or_else(|| panic!("fake fixture: {path:?} vanished"));
        if !named_streams_ok {
            panic!("fake fixture: the volume of {path:?} cannot hold named streams");
        }
        if node.streams.iter().any(|(n, _)| n == name) {
            panic!("fake fixture: stream {name:?} already exists on {path:?}");
        }
        let pos = node.streams.partition_point(|(n, _)| n.as_str() < name);
        node.streams.insert(pos, (name.to_string(), bytes));
        // Fixture state models a PRE-EXISTING world, so what the fixtures
        // seed is durable by definition — the same rule write_file applies
        // to primary content. Without this snapshot, every crash sweep
        // silently truncates the seeded stream on the source at the crash,
        // and recovery reads a world nobody ever lived in.
        let streams = node.streams.clone();
        node.durable_streams = Some(streams);
    }
    /// Let another program have the file at `path` open for writing: it can be read and
    /// not held.
    pub fn open_elsewhere(&mut self, path: &str, open: bool) {
        let key = self.fixture_key(path);
        if open {
            self.open_elsewhere.insert(key);
        } else {
            self.open_elsewhere.remove(&key);
        }
    }
    // ---- the Recycle Bin ----
    /// Give the volume at `root` a Recycle Bin that holds `capacity` bytes.
    pub fn add_bin(&mut self, root: &str, capacity: u64) {
        let root = fixture_norm(root);
        self.create_dir(&format!("{root}/{BIN}"));
        self.bins.insert(root, FakeBin { capacity, on: true });
    }
    /// Turn the bin at `root` on or off, as its properties do.
    pub fn switch_bin(&mut self, root: &str, on: bool) {
        self.fixture_bin(root).on = on;
    }
    /// Take the drive at `root` away with everything on it.
    pub fn unplug(&mut self, root: &str) -> Unplugged {
        let root = fixture_norm(root);
        let inside = format!("{root}/");
        let keys: Vec<String> = self
            .nodes
            .keys()
            .filter(|key| **key == root || key.starts_with(&inside))
            .cloned()
            .collect();
        Unplugged {
            nodes: keys
                .into_iter()
                .map(|key| {
                    let node = self.nodes.remove(&key).expect("fake: listed just now");
                    (key, node)
                })
                .collect(),
            volume: self
                .volumes
                .remove(&root)
                .unwrap_or_else(|| panic!("fake fixture: nothing is mounted at {root}")),
            bin: self.bins.remove(&root),
            root,
        }
    }
    /// Give a drive its letter back; whatever has it now goes.
    pub fn plug_in(&mut self, drive: Unplugged) {
        if self.volumes.contains_key(&drive.root) {
            self.unplug(&drive.root);
        }
        self.nodes.extend(drive.nodes);
        self.bins
            .extend(drive.bin.map(|bin| (drive.root.clone(), bin)));
        self.volumes.insert(drive.root, drive.volume);
    }
    /// Change how much the bin at `root` holds.
    pub fn resize_bin(&mut self, root: &str, capacity: u64) {
        self.fixture_bin(root).capacity = capacity;
    }
    fn fixture_bin(&mut self, root: &str) -> &mut FakeBin {
        self.bins
            .get_mut(&fixture_norm(root))
            .unwrap_or_else(|| panic!("fake fixture: no bin on {root}"))
    }
    /// Delete everything in the bin at `root` for good.
    pub fn empty_bin(&mut self, root: &str) {
        let inside = format!("{}/{BIN}/", fixture_norm(root));
        self.nodes.retain(|key, _| !key.starts_with(&inside));
    }
    /// What Windows does the next time `path` is sent to the bin. Once.
    pub fn bin_does(&mut self, path: &str, trouble: BinTrouble) {
        self.bin_trouble.insert(fixture_norm(path), trouble);
    }
    /// The move that a helper which could not be ended makes after all.
    pub fn late_recycle(&mut self, path: &str) {
        let key = self.fixture_key(path);
        self.move_to_bin(&key, Path::new(path));
    }
    /// What is in the bin at `root`: each item's name there and where it came from.
    pub fn in_the_bin(&self, root: &str) -> Vec<(String, String)> {
        let inside = format!("{}/{BIN}/", fixture_norm(root));
        self.nodes
            .keys()
            .filter_map(|key| key.strip_prefix(&inside))
            .filter(|name| name.starts_with("$R") && !name.contains('/'))
            .map(|name| {
                let record = self.nodes.get(&format!("{inside}{}", record_name(name)));
                let from = record.map(|node| String::from_utf8_lossy(&node.content).into_owned());
                (name.to_string(), from.unwrap_or_default())
            })
            .collect()
    }
    /// How many items each call to the bin carried.
    pub fn batches(&self) -> &[usize] {
        &self.batches
    }
    fn move_to_bin(&mut self, key: &str, original: &Path) -> BinTicket {
        let root = volume_of_key(key).to_string();
        let extension = Path::new(key)
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let payload = format!("$R{:06}{extension}", self.next_payload);
        self.next_payload += 1;
        let identity = self.nodes[key].identity;
        self.before_rename(key);
        self.move_subtree(key, &format!("{root}/{BIN}/{payload}"));
        if let Some((parent, _)) = split_last(key) {
            self.touch(parent);
        }
        let deleted = self.tick();
        let mut record = Node::file(
            self.alloc_identity(&root),
            original.to_string_lossy().as_bytes().to_vec(),
            None,
            Times {
                created: deleted,
                modified: deleted,
            },
            Attrs::default(),
        );
        record.durable = Some(record.content.clone());
        self.nodes
            .insert(format!("{root}/{BIN}/{}", record_name(&payload)), record);
        BinTicket {
            identity,
            original: original.to_path_buf(),
            payload,
            deleted: Some(deleted),
        }
    }
    /// Let another program read the file at `path` without letting it be deleted, as a
    /// media player does.
    pub fn read_elsewhere(&mut self, path: &str) {
        let key = self.fixture_key(path);
        self.read_elsewhere.insert(key);
    }
    // ---- fault injection ----
    /// Make the next copy fail to write its journal line.
    pub fn fail_copy_line(&mut self) {
        self.fail_copy_line = true;
    }
    /// Arm a one-shot failure at trait call `call`: that call then fails with
    /// `io::Error::other(...)` before mutating anything; arming replaces it.
    pub fn fail_at(&mut self, call: usize) {
        self.arm = Some(Arm::Fail(call));
    }
    /// Close a journal as a process exit does: the lock goes away and pending
    /// lines are lost unless flushed. Panics when the store is absent.
    pub fn close_journal(&mut self, path: &str) {
        let key = fixture_norm(path);
        match self.journals.get_mut(&key) {
            Some(store) => {
                store.pending.clear();
                store.locked = false;
                store.claimed = false;
            }
            None => panic!("fake fixture: no journal at {path:?}"),
        }
    }
    /// Arm a one-shot mid-run mutation: when trait call `at_call` completes
    /// (either result), `apply` runs against the fake. This drives the
    /// acceptance scenarios where the world moves while the operation is in
    /// flight — a source swapped between its copy and its deletion, a parent
    /// exchanged for a fresh directory — on one thread. Fixture helper; the
    /// closure runs outside the fault and counter machinery.
    pub fn mutate_at<F: FnOnce(&mut FakeFs) + 'static>(&mut self, at_call: usize, apply: F) {
        self.mutation = Some(Mutation {
            at_call,
            apply: Box::new(apply),
        });
    }

    /// Replace a path's file with a NEW inode carrying `contents` (a new
    /// identity, durable): the model of a different file taking the name.
    /// A path that no longer exists (the operation already deleted it) is
    /// left alone: there is nothing to swap. Panics on a directory.
    pub fn replace_file(&mut self, path: &str, contents: Vec<u8>) {
        let Some(key) = self.resolve_norm(&fixture_norm(path)) else {
            return;
        };
        if self.nodes.get(&key).is_some_and(|node| node.is_dir) {
            panic!("fake fixture: {path:?} is a directory");
        }
        let held = self
            .nodes
            .get(&key)
            .is_some_and(|node| self.is_held(node.identity));
        if held {
            // The hold shares read only: the swap cannot get through.
            self.blocked_writes.push(self.calls);
            return;
        }
        let volume = volume_of_key(&key).to_string();
        let identity = self.alloc_identity(&volume);
        let node = self.nodes.get_mut(&key).expect("fake fixture: vanished");
        node.identity = identity;
        node.content = contents.clone();
        node.durable = Some(contents);
        self.clock += 10;
        node.times.modified = self.clock;
    }

    /// Exchange a directory for a fresh one with a NEW identity (the model
    /// of a destination parent swapped for another folder, review §6 gate
    /// 16). Children do not survive the swap. Panics on fixture misuse.
    pub fn reidentity_dir(&mut self, path: &str) {
        let key = self.fixture_key(path);
        let prefix = format!("{key}/");
        let mut subtree = vec![key.clone()];
        subtree.extend(
            self.nodes
                .range(prefix.clone()..)
                .take_while(|(child, _)| child.starts_with(prefix.as_str()))
                .map(|(child, _)| child.clone()),
        );
        for child in subtree {
            self.nodes.remove(&child);
        }
        let volume = volume_of_key(&key).to_string();
        let identity = self.alloc_identity(&volume);
        self.nodes.insert(key, Node::dir(identity));
    }

    /// Take back an armed fault (crash or failure). Post-run helpers call this
    /// so a fault the run never reached cannot fire inside a helper.
    /// The call numbers at which [`Fs::remove_via`] ran: the destructive
    /// boundaries of a run, for tests that must know where the world may
    /// no longer move.
    pub fn remove_via_calls(&self) -> &[usize] {
        &self.remove_via_calls
    }

    /// The call numbers of fixture writes a hold blocked: the operation
    /// never saw those contents, exactly as a real sharing handle would
    /// refuse them.
    pub fn blocked_writes(&self) -> &[usize] {
        &self.blocked_writes
    }

    pub fn disarm(&mut self) {
        self.arm = None;
        self.mutation = None;
        // Disarming stands in for booting the fresh process the crash model
        // simulates: post-crash introspection (reconcile, resume, the
        // suite's reads) runs in that new process, where nothing is dead.
        self.crashed = false;
    }
    /// Arm a one-shot crash at trait call `call`: the counted call executes
    /// normally, then [`FakeFs::crash`] runs immediately (own errors included).
    pub fn crash_at(&mut self, call: usize) {
        self.arm = Some(Arm::Crash(call));
    }
    /// Arm a one-shot process death at trait call `call`: the counted call executes
    /// normally, then [`FakeFs::kill`] runs.
    pub fn kill_at(&mut self, call: usize) {
        self.arm = Some(Arm::Kill(call));
    }
    /// [`FakeFs::kill_at`], with the process dying halfway through the content if the
    /// call is a copy.
    pub fn kill_mid_copy_at(&mut self, call: usize) {
        self.arm = Some(Arm::KillMidCopy(call));
    }
    /// End the process, power still on; see the module documentation.
    pub fn kill(&mut self) {
        for store in self.journals.values_mut() {
            store.locked = false;
            store.claimed = false;
        }
        self.holds.clear();
        self.crashed = true;
    }
    /// Let every power cut from here on take back renames; see the module documentation.
    pub fn lose_renames(&mut self, which: LostRenames) {
        self.lose_renames = Some(which);
    }
    /// Note that the entry at `key` is about to be renamed.
    fn before_rename(&mut self, key: &str) {
        if self.lose_renames.is_none() {
            return;
        }
        let root = volume_of_key(key).to_string();
        let on_it = |other: &&String| volume_of_key(other) == root;
        let before = self.nodes.iter().filter(|(other, _)| on_it(other));
        self.unwritten.push(Unwritten {
            before: before
                .map(|(key, node)| (key.clone(), node.clone()))
                .collect(),
            entry: self.nodes[key].identity,
            root,
        });
    }
    /// The volume at `root` writes everything up to the last thing done to `entry`.
    fn written(&mut self, root: &str, entry: FileIdentity) {
        let last = self.unwritten.iter().rposition(|rename| {
            let new_since = || rename.before.values().all(|node| node.identity != entry);
            rename.root == root && (rename.entry == entry || new_since())
        });
        if let Some(last) = last {
            let mut at = 0;
            self.unwritten.retain(|rename| {
                at += 1;
                rename.root != root || at > last + 1
            });
        }
    }
    /// Take back what the volumes had not written.
    fn forget_unwritten(&mut self) {
        let Some(lost) = self.lose_renames else {
            return;
        };
        let unwritten = std::mem::take(&mut self.unwritten);
        let roots: BTreeSet<String> = unwritten.iter().map(|one| one.root.clone()).collect();
        for root in roots {
            let mut on_it = unwritten.iter().filter(|one| one.root == root).rev();
            let Some(first) = on_it.by_ref().take(lost.newest).last() else {
                continue;
            };
            // Content has its own way to the device.
            let now: BTreeMap<FileIdentity, Node> = self
                .nodes
                .iter()
                .filter(|(key, _)| volume_of_key(key) == root)
                .map(|(_, node)| (node.identity, node.clone()))
                .collect();
            self.nodes.retain(|key, _| volume_of_key(key) != root);
            for (key, node) in &first.before {
                let mut node = node.clone();
                if let Some(now) = now.get(&node.identity) {
                    node.durable = now.durable.clone();
                    node.durable_streams = now.durable_streams.clone();
                }
                self.nodes.insert(key.clone(), node);
            }
        }
    }
    /// Model power loss; see the module documentation for the full model. The journal's
    /// tail is intact unless [`FakeFs::crash_torn_journal`] follows.
    pub fn crash(&mut self) {
        self.forget_unwritten();
        for node in self.nodes.values_mut() {
            if node.is_dir {
                continue;
            }
            // What is left is on the disk: the next power cut takes nothing more.
            node.content = node.durable.clone().unwrap_or_default();
            node.durable = Some(node.content.clone());
            let durable_streams = node.durable_streams.take();
            for (name, content) in &mut node.streams {
                let kept = durable_streams
                    .as_ref()
                    .and_then(|d| d.iter().find(|(n, _)| *n == *name))
                    .map(|(_, c)| c.len())
                    .unwrap_or(0);
                content.truncate(kept);
            }
            node.durable_streams = Some(node.streams.clone());
        }
        for store in self.journals.values_mut() {
            store.pending.clear();
            store.locked = false;
            store.claimed = false;
        }
        self.holds.clear();
        // The process is dead from here on: every later call fails at the
        // door (see [`FakeFs::crashed`]). A crash that let the engine keep
        // journalling and deleting would model a power cut nobody had.
        self.crashed = true;
    }
    /// Cut the last line of every journal to half its bytes. Call after a crash.
    pub fn crash_torn_journal(&mut self) {
        for store in self.journals.values_mut() {
            if let Some(last) = store.pending.last_mut().or(store.durable.last_mut()) {
                last.truncate(last.len() / 2);
            }
        }
    }
    /// Take the line end off the last line of the journal at `path`: a crash cut the append
    /// exactly there.
    pub fn cut_line_end(&mut self, path: &str) {
        let store = self
            .journals
            .get_mut(&fixture_norm(path))
            .unwrap_or_else(|| panic!("fake fixture: no journal at {path:?}"));
        let last = store.pending.last_mut().or(store.durable.last_mut());
        assert_eq!(last.and_then(Vec::pop), Some(b'\n'), "no whole last line");
    }
    // ---- introspection for the invariant suite ----
    /// How many counted [`Fs`] trait calls have been made so far.
    pub fn calls(&self) -> usize {
        self.calls
    }
    /// How many renames were ready to wait for a program that has the file open.
    pub fn patient_renames(&self) -> usize {
        self.patient_renames
    }
    /// How often a journal was pushed to the device.
    pub fn journal_flushes(&self) -> usize {
        self.journal_flushes
    }
    /// How many durable lines the journal at `path` holds (0 when none exists).
    pub fn journal_durable_line_count(&self, path: &Path) -> usize {
        normalize(path)
            .and_then(|key| self.journals.get(&key))
            .map_or(0, |store| store.durable.len())
    }
    /// The whole tree as path-sorted entries; volume roots included.
    pub fn tree(&self) -> Vec<FakePathInfo> {
        self.nodes
            .iter()
            .map(|(key, node)| {
                let info = self.info_of(key);
                FakePathInfo {
                    path: key.clone(),
                    is_dir: info.is_dir(),
                    size: info.size,
                    identity: info.identity,
                    times: info.times,
                    attrs: info.attrs,
                    reparse: info.reparse,
                    stream_count: node.streams.len(),
                }
            })
            .collect()
    }
    /// A file's visible content; `None` for directories and absent paths.
    pub fn contents(&self, path: &Path) -> Option<Vec<u8>> {
        let node = self.nodes.get(&self.resolve(path)?)?;
        if node.is_dir {
            return None;
        }
        Some(node.content.clone())
    }
    /// A file's durable snapshot; `None` if absent, a directory, or never flushed.
    pub fn durable_contents(&self, path: &Path) -> Option<Vec<u8>> {
        let node = self.nodes.get(&self.resolve(path)?)?;
        if node.is_dir {
            return None;
        }
        node.durable.clone()
    }
    /// How many holds are active right now; a crash clears them all.
    pub fn holds_active(&self) -> usize {
        self.holds.len()
    }
    /// The derived free space at `root` (`None` when unmounted).
    pub fn volume_free(&self, root: &str) -> Option<u64> {
        let norm = normalize(Path::new(root))?;
        let (vol_root, _) = split_root(&norm);
        let base = self.volumes.get(vol_root)?.base_free;
        Some(base.saturating_sub(self.used_bytes(vol_root)))
    }
    // ---- internals ----
    /// Advance the counter and apply the armed fault: a Fail returns before the
    /// work, a Crash runs after it (even on the work's own error).
    fn guarded<T>(&mut self, op: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        self.calls += 1;
        if self.crashed {
            // The crash already happened; the caller's process is a dead one
            // making a call from beyond the power cut. Nothing runs.
            return Err(io::Error::other(
                "the process crashed; no call runs after it",
            ));
        }
        let mutation = self
            .mutation
            .take_if(|m| m.at_call == self.calls)
            .map(|m| m.apply);
        if mutation.is_none()
            && !matches!(&self.arm, Some(Arm::Fail(n)) if *n == self.calls)
            && !matches!(
                &self.arm,
                Some(Arm::Crash(n) | Arm::Kill(n) | Arm::KillMidCopy(n)) if *n == self.calls
            )
        {
            return op(self);
        }
        if let Some(apply) = mutation {
            // The call runs first (either result); the world then moves.
            let out = op(self);
            let apply = apply;
            apply(self);
            return out;
        }
        let arm = self.arm.take();
        if matches!(arm, Some(Arm::Fail(_))) {
            return Err(io::Error::other(format!(
                "injected failure at call {}",
                self.calls
            )));
        }
        self.cut_copy = matches!(arm, Some(Arm::KillMidCopy(_)));
        let out = op(self);
        self.cut_copy = false;
        if matches!(arm, Some(Arm::Crash(_))) {
            self.crash();
        } else {
            self.kill();
        }
        out
    }
    /// Allocate the next identity on a volume; never reused, even after deletes.
    fn alloc_identity(&mut self, root: &str) -> FileIdentity {
        let vol = self
            .volumes
            .get_mut(root)
            .expect("fake: entry outside the mounted volumes");
        vol.next_file += 1;
        FileIdentity {
            volume: vol.id,
            file: vol.next_file,
        }
    }
    fn is_held(&self, identity: FileIdentity) -> bool {
        self.holds.iter().any(|h| h.identity == identity)
    }
    /// The date of the next change: later than every one before it.
    fn tick(&mut self) -> i64 {
        self.clock += 10;
        self.clock
    }
    /// An entry of the folder at `parent_key` came, went or changed its name.
    fn touch(&mut self, parent_key: &str) {
        let now = self.tick();
        if let Some(node) = self.nodes.get_mut(parent_key) {
            node.times.modified = now;
        }
    }
    fn caps_of_key(&self, key: &str) -> &VolumeCaps {
        &self.volumes[volume_of_key(key)].caps
    }
    /// Insert a directory under an existing directory key; returns its key.
    fn insert_dir(&mut self, dir_key: &str, name: &str) -> String {
        let identity = self.alloc_identity(volume_of_key(dir_key));
        let key = format!("{dir_key}/{name}");
        self.nodes.insert(key.clone(), Node::dir(identity));
        key
    }
    /// The stored key of `dir`'s child `name`, honouring case rules; occupancy check.
    fn child_key(&self, dir_key: &str, name: &str) -> Option<String> {
        let prefix = format!("{dir_key}/");
        let sensitive = self.caps_of_key(dir_key).case_sensitive_dirs;
        for key in self.nodes.keys() {
            let Some(rest) = key.strip_prefix(prefix.as_str()) else {
                continue;
            };
            let hit = rest == name || !sensitive && rest.to_lowercase() == name.to_lowercase();
            if hit {
                return Some(key.clone());
            }
        }
        None
    }
    /// Resolve a normalized path to its stored key; files hide what is below them.
    fn resolve_norm(&self, norm: &str) -> Option<String> {
        let (root, rest) = split_root(norm);
        if !self.volumes.contains_key(root) {
            return None;
        }
        let mut cur = root.to_string();
        for name in rest.split('/').filter(|n| !n.is_empty()) {
            // Everything but the last component is walked through, links too.
            cur = self.child_key(&self.follow(cur)?, name)?;
        }
        Some(cur)
    }
    /// The entry a link leads to, and any other entry itself.
    fn follow(&self, key: String) -> Option<String> {
        match self.nodes.get(&key)?.link_target.clone() {
            Some(target) => self.follow(self.resolve_norm(&target)?),
            None => Some(key),
        }
    }
    fn resolve(&self, path: &Path) -> Option<String> {
        self.resolve_norm(&normalize(path)?)
    }
    /// Resolve `path`'s parent to its stored key plus the final component as
    /// spelled. `None` for unusable paths or a missing parent.
    fn resolve_parent(&self, path: &Path) -> Option<(String, String)> {
        let norm = normalize(path)?;
        let (parent, name) = split_last(&norm)?;
        let parent_key = self.follow(self.resolve_norm(parent)?)?;
        Some((parent_key, name.to_string()))
    }
    /// The stored key a fixture path resolves to, panicking otherwise.
    fn fixture_key(&self, path: &str) -> String {
        let norm = fixture_norm(path);
        self.resolve_norm(&norm)
            .unwrap_or_else(|| panic!("fake fixture: {path:?} does not resolve"))
    }
    /// Every content byte held at or below `key`, a volume's root or any other entry;
    /// directories hold nothing.
    fn used_bytes(&self, root: &str) -> u64 {
        let mut total = 0u64;
        let inside = format!("{root}/");
        for (key, node) in &self.nodes {
            if (key == root || key.starts_with(&inside)) && !node.is_dir {
                let streams: u64 = node.streams.iter().map(|(_, c)| c.len() as u64).sum();
                total += node.content.len() as u64 + streams;
            }
        }
        total
    }
    /// The metadata one entry shows across the [`Fs`] boundary.
    fn info_of(&self, key: &str) -> FileInfo {
        let node = &self.nodes[key];
        let caps = self.caps_of_key(key);
        let mut size = node.content.len() as u64;
        if node.is_dir {
            size = 0;
        }
        FileInfo {
            identity: visible_identity(node.identity, caps),
            size,
            alt_stream_bytes: node.streams.iter().map(|(_, c)| c.len() as u64).sum(),
            has_alt_streams: !node.streams.is_empty(),
            times: node.times,
            attrs: node.attrs,
            reparse: node.reparse,
        }
    }
    /// Move an entry (and any subtree) to a new key; identities travel unchanged.
    fn move_subtree(&mut self, from_key: &str, to_key: &str) {
        let prefix = format!("{from_key}/");
        let keys: Vec<String> = self
            .nodes
            .range(from_key.to_string()..)
            .map(|(k, _)| k.clone())
            .take_while(|k| k == from_key || k.starts_with(prefix.as_str()))
            .collect();
        for key in keys {
            let node = self.nodes.remove(&key).expect("fake: key vanished");
            let new_key = if key == from_key {
                to_key.to_string()
            } else {
                format!("{to_key}/{}", &key[from_key.len() + 1..])
            };
            self.nodes.insert(new_key, node);
        }
    }
    /// The open, locked journal store at `path`; `journal not open` otherwise.
    fn journal_store_mut(&mut self, path: &Path) -> io::Result<&mut JournalStore> {
        let key = normalize(path).ok_or_else(not_found)?;
        match self.journals.get_mut(&key) {
            Some(store) if store.locked || store.claimed => Ok(store),
            _ => Err(io::Error::other("journal not open")),
        }
    }
    // ---- trait work, one `*_impl` per counted call ----
    fn stat_impl(&mut self, path: &Path) -> io::Result<FileInfo> {
        let key = self.resolve(path).ok_or_else(not_found)?;
        Ok(self.info_of(&key))
    }
    fn read_dir_impl(&mut self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let key = self
            .resolve(path)
            .and_then(|key| self.follow(key))
            .ok_or_else(not_found)?;
        if !self.nodes.get(&key).is_some_and(|n| n.is_dir) {
            return Err(not_found());
        }
        let prefix = format!("{key}/");
        let entries = self
            .nodes
            .range(prefix.clone()..)
            .take_while(|(child, _)| child.starts_with(&prefix))
            // Direct children only: a descendant's remainder carries a
            // separator and belongs to a deeper directory.
            .filter(|(child, _)| !child[prefix.len()..].contains('/'))
            .map(|(child, _)| DirEntry {
                name: child[prefix.len()..].to_string(),
                name_is_approximate: self.approximate.contains(child),
                on_disk: self.on_disk.get(child).copied().unwrap_or_default(),
                info: FileInfo {
                    // Windows cannot list named streams; neither does this.
                    has_alt_streams: false,
                    alt_stream_bytes: 0,
                    ..self.info_of(child)
                },
            })
            .collect();
        Ok(entries)
    }
    fn volume_impl(&mut self, path: &Path) -> io::Result<VolumeInfo> {
        let key = self
            .resolve(path)
            .and_then(|key| self.follow(key))
            .ok_or_else(not_found)?;
        let (root, _) = split_root(&key);
        let vol = self.volumes.get(root).ok_or_else(not_found)?;
        let free = vol.base_free.saturating_sub(self.used_bytes(root));
        Ok(VolumeInfo {
            id: vol.id,
            free_bytes: free,
            caps: vol.caps,
        })
    }
    fn final_path_impl(&mut self, path: &Path) -> io::Result<PathBuf> {
        self.resolve(path)
            .and_then(|key| self.follow(key))
            // As Windows says it: a drive's root ends in a separator, and names join to it.
            .map(|key| match key.strip_suffix(':') {
                Some(_) => PathBuf::from(format!("{key}/")),
                None => PathBuf::from(key),
            })
            .ok_or_else(not_found)
    }
    fn fingerprint_impl(&mut self, path: &Path) -> io::Result<ContentFingerprint> {
        let key = self.resolve(path).ok_or_else(not_found)?;
        let node = self.nodes.get(&key).expect("fake: resolved key vanished");
        if node.is_dir {
            return Err(io::Error::other("is a directory"));
        }
        if node.reparse.is_some() {
            return Err(io::Error::other("a link has no content of its own"));
        }
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        fnv_bytes(&mut hash, b"F");
        fnv_bytes(&mut hash, &node.content.len().to_le_bytes());
        fnv_bytes(&mut hash, &node.content);
        for (name, bytes) in &node.streams {
            fnv_bytes(&mut hash, name.as_bytes());
            fnv_bytes(&mut hash, &[0xFF]);
            fnv_bytes(&mut hash, &bytes.len().to_le_bytes());
            fnv_bytes(&mut hash, bytes);
        }
        Ok(ContentFingerprint(hash.to_be_bytes().to_vec()))
    }
    fn create_dir_impl(&mut self, path: &Path) -> io::Result<Option<FileIdentity>> {
        let norm = normalize(path).ok_or_else(not_found)?;
        if self.volumes.contains_key(&norm) {
            return Err(already_exists("name is taken"));
        }
        let (parent_key, name) = self.resolve_parent(path).ok_or_else(not_found)?;
        if !self.nodes.get(&parent_key).is_some_and(|n| n.is_dir) {
            return Err(not_found());
        }
        if self.child_key(&parent_key, &name).is_some() {
            return Err(already_exists("name is taken"));
        }
        let identity = self.alloc_identity(volume_of_key(&parent_key));
        let now = self.tick();
        let mut node = Node::dir(identity);
        node.times = Times {
            created: now,
            modified: now,
        };
        self.nodes.insert(format!("{parent_key}/{name}"), node);
        self.touch(&parent_key);
        Ok(visible_identity(identity, self.caps_of_key(&parent_key)))
    }
    /// The journal line a copy writes on its way; part of the copy's own call.
    fn write_from_copy(&mut self, line: &JournalLine) -> io::Result<()> {
        if std::mem::take(&mut self.fail_copy_line) {
            return Err(io::Error::other(
                "injected failure of a copy's journal line",
            ));
        }
        self.journal_append_impl(&line.path, &line.bytes)?;
        if line.flush {
            self.journal_flush_impl(&line.path)?;
        }
        Ok(())
    }
    fn copy_file_impl(
        &mut self,
        source: &Path,
        destination: &Path,
        progress: &mut dyn CopyProgress,
    ) -> io::Result<()> {
        let src_key = self.resolve(source).ok_or_else(not_found)?;
        let src = self.nodes.get(&src_key).ok_or_else(not_found)?;
        if src.reparse.is_some() {
            return Err(io::Error::other("fake cannot copy reparse points"));
        }
        if src.is_dir {
            return Err(io::Error::other("is a directory"));
        }
        let content = src.content.clone();
        let streams = src.streams.clone();
        let (mut times, attrs) = (src.times, src.attrs);
        let (parent_key, name) = self.resolve_parent(destination).ok_or_else(not_found)?;
        if !self.nodes.get(&parent_key).is_some_and(|n| n.is_dir) {
            return Err(not_found());
        }
        if self.child_key(&parent_key, &name).is_some() {
            return Err(already_exists("destination exists"));
        }
        let dest_root = volume_of_key(&parent_key).to_string();
        let attrs = attrs.without(
            self.lost_on_copy
                .get(&dest_root)
                .copied()
                .unwrap_or_default(),
        );
        if self.created_anew.contains(&dest_root) {
            times.created = self.tick();
        }
        let identity = self.alloc_identity(&dest_root);
        let dest_key = format!("{parent_key}/{name}");
        self.nodes.insert(
            dest_key.clone(),
            Node::file(identity, Vec::new(), None, times, attrs),
        );
        self.touch(&parent_key);
        // The destination identity comes from the destination handle when the
        // first stream starts (PLAN §5.4): report it before any progress step.
        // Where the volume has no identities to compare, there is none to report.
        if let Some(identity) = visible_identity(identity, self.caps_of_key(&dest_key))
            && !self.copies_unnamed
        {
            progress.destination_identity(identity);
            if let Some(line) = progress.journal_line() {
                let written = self.write_from_copy(&line);
                progress.journal_written(written);
            }
        }
        let total = content.len() as u64;
        let mut cancelled = false;
        let mut copied = 0u64;
        if total == 0 {
            progress.progress(0, 0);
            cancelled = progress.flow() == Flow::Cancel;
        }
        for chunk in content.chunks(CHUNK) {
            if let Some(node) = self.nodes.get_mut(&dest_key) {
                node.content.extend_from_slice(chunk);
            }
            copied += chunk.len() as u64;
            if self.cut_copy && copied * 2 >= total {
                // The process dies here: half the bytes, and the date of the writing.
                let now = self.tick();
                if let Some(node) = self.nodes.get_mut(&dest_key) {
                    node.content.truncate(total as usize / 2);
                    node.times.modified = now;
                }
                return Err(io::Error::other("the process died"));
            }
            progress.progress(copied, total);
            if progress.flow() == Flow::Cancel {
                cancelled = true;
                break;
            }
        }
        if cancelled {
            // `COPYFILE2_PROGRESS_CANCEL` deletes the partial destination.
            self.nodes.remove(&dest_key);
            self.touch(&parent_key);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "copy cancelled"));
        }
        if self.volumes[&dest_root].caps.named_streams
            && !streams.is_empty()
            && let Some(node) = self.nodes.get_mut(&dest_key)
        {
            node.streams = streams;
        }
        if let Some(what) = self.loss_on_copy.get(&dest_root) {
            progress.lost(what);
        }
        Ok(())
    }
    fn rename_noreplace_impl(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let from_key = self.resolve(from).ok_or_else(not_found)?;
        let to_norm = normalize(to).ok_or_else(not_found)?;
        if volume_of_key(&from_key) != volume_of_key(&to_norm) {
            return Err(io::Error::other("cannot rename across volumes"));
        }
        let (to_parent, to_name) = split_last(&to_norm).ok_or_else(not_found)?;
        let to_parent_key = self.resolve_norm(to_parent).ok_or_else(not_found)?;
        if !self.nodes.get(&to_parent_key).is_some_and(|n| n.is_dir) {
            return Err(not_found());
        }
        let conflict = self
            .child_key(&to_parent_key, to_name)
            .is_some_and(|existing| existing != from_key);
        if conflict {
            return Err(already_exists("destination exists"));
        }
        // The target is the entry itself: allowed, so a case-only rename can
        // re-store the name with new casing.
        if self.open_elsewhere.contains(&from_key) || self.read_elsewhere.contains(&from_key) {
            return Err(io::Error::other("the file is in use"));
        }
        if self.is_held(self.nodes[&from_key].identity) {
            return Err(io::Error::other("file is held"));
        }
        let to_key = format!("{to_parent_key}/{to_name}");
        if to_key == from_key {
            return Ok(());
        }
        if to_key.starts_with(&format!("{from_key}/")) {
            return Err(io::Error::other("cannot rename a directory into itself"));
        }
        self.before_rename(&from_key);
        self.move_subtree(&from_key, &to_key);
        if let Some((from_parent, _)) = split_last(&from_key) {
            self.touch(from_parent);
        }
        self.touch(&to_parent_key);
        Ok(())
    }
    /// A rename that is on the device when it returns, with all before it on its volume.
    fn rename_durably_impl(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.rename_noreplace_impl(from, to)?;
        let key = self.resolve(to).ok_or_else(not_found)?;
        let entry = self.nodes[&key].identity;
        if !self.lose_renames.is_some_and(|lost| lost.even_durable) {
            self.written(volume_of_key(&key), entry);
        }
        Ok(())
    }
    fn flush_impl(&mut self, path: &Path) -> io::Result<()> {
        let key = self.resolve(path).ok_or_else(not_found)?;
        let node = &self.nodes[&key];
        let (is_dir, entry) = (node.is_dir, node.identity);
        // A directory has no content of its own to push.
        if is_dir {
            self.written(volume_of_key(&key), entry);
            return Ok(());
        }
        if self.is_held(entry) {
            return Err(io::Error::other("file is held"));
        }
        self.written(volume_of_key(&key), entry);
        let node = self.nodes.get_mut(&key).ok_or_else(not_found)?;
        node.durable = Some(node.content.clone());
        node.durable_streams = Some(node.streams.clone());
        Ok(())
    }
    fn hold_impl(&mut self, path: &Path, to_read: bool) -> io::Result<Hold> {
        let key = self.resolve(path).ok_or_else(not_found)?;
        let node = &self.nodes[&key];
        if node.reparse.is_some() {
            return Err(io::Error::other("a link is never held"));
        }
        let identity = node.identity;
        // Neither kind lets the other in: one may delete, and one forbids that.
        let in_the_way = |held: &Held| held.identity == identity && held.to_read != to_read;
        if self.open_elsewhere.contains(&key)
            || !to_read && self.read_elsewhere.contains(&key)
            || self.holds.iter().any(in_the_way)
        {
            return Err(io::Error::other("the file is in use"));
        }
        let shown = visible_identity(identity, self.caps_of_key(&key));
        let id = self.next_hold;
        self.next_hold += 1;
        self.holds.push(Held {
            id,
            identity,
            key,
            to_read,
        });
        Ok(Hold {
            identity: shown,
            id,
        })
    }
    fn remove_via_impl(&mut self, hold: &Hold) -> io::Result<()> {
        self.remove_via_calls.push(self.calls);
        let Some(at) = self
            .holds
            .iter()
            .position(|h| h.id == hold.id && !h.to_read)
        else {
            return Err(not_found());
        };
        // Find the inode by identity: an entry retargeted to another inode stays
        // untouched; the hold is used up.
        let held = self.holds.remove(at);
        let key = Some(held.key)
            .filter(|key| {
                self.nodes
                    .get(key)
                    .is_some_and(|node| node.identity == held.identity)
            })
            .or_else(|| {
                self.nodes
                    .iter()
                    .find(|(_, node)| node.identity == held.identity)
                    .map(|(key, _)| key.clone())
            });
        let Some(key) = key else {
            return Err(not_found());
        };
        let prefix = format!("{key}/");
        self.nodes.remove(&key);
        let subtree: Vec<String> = self
            .nodes
            .range(key.clone()..)
            .map(|(k, _)| k.clone())
            .take_while(|k| k.starts_with(prefix.as_str()))
            .collect();
        for k in subtree {
            self.nodes.remove(&k);
        }
        if let Some((parent, _)) = split_last(&key) {
            self.touch(parent);
        }
        Ok(())
    }
    fn remove_dir_if_empty_impl(&mut self, path: &Path) -> io::Result<()> {
        let key = self.resolve(path).ok_or_else(not_found)?;
        let node = self.nodes.get(&key).ok_or_else(not_found)?;
        if !node.is_dir {
            return Err(not_found());
        }
        if node.reparse.is_some() {
            return Err(io::Error::other("a link, not a directory"));
        }
        if self.is_held(node.identity) {
            return Err(io::Error::other("file is held"));
        }
        let prefix = format!("{key}/");
        if self.nodes.keys().any(|k| k.starts_with(&prefix)) {
            return Err(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                "directory not empty",
            ));
        }
        self.nodes.remove(&key);
        if let Some((parent, _)) = split_last(&key) {
            self.touch(parent);
        }
        Ok(())
    }
    fn adds_nothing_impl(&mut self, partial: &Path, source: &Path) -> io::Result<bool> {
        let partial = self.resolve(partial).ok_or_else(not_found)?;
        let source = self.resolve(source).ok_or_else(not_found)?;
        let (partial, source) = (&self.nodes[&partial], &self.nodes[&source]);
        if partial.is_dir || source.is_dir || partial.reparse.is_some() || source.reparse.is_some()
        {
            return Err(io::Error::other("only files compare"));
        }
        let within = |part: &[u8], whole: &[u8]| {
            part.len() <= whole.len()
                && part
                    .chunks(4096)
                    .zip(whole.chunks(4096))
                    .all(|(p, w)| p == &w[..p.len()] || p.iter().all(|b| *b == 0))
        };
        Ok(within(&partial.content, &source.content)
            && partial.streams.iter().all(|(name, bytes)| {
                source
                    .streams
                    .iter()
                    .find(|(n, _)| n == name)
                    .is_some_and(|(_, whole)| within(bytes, whole))
            }))
    }
    fn journal_claim_impl(&mut self, path: &Path) -> io::Result<()> {
        let key = normalize(path).ok_or_else(not_found)?;
        match self.journals.get_mut(&key) {
            None => Err(not_found()),
            Some(store) if store.elsewhere => Err(journal_busy()),
            Some(store) => {
                store.claimed = true;
                Ok(())
            }
        }
    }
    fn set_dir_info_impl(&mut self, path: &Path, times: Times, attrs: Attrs) -> io::Result<()> {
        let key = self.resolve(path).ok_or_else(not_found)?;
        let root = volume_of_key(&key);
        let attrs = attrs.without(self.lost_on_copy.get(root).copied().unwrap_or_default());
        let keeps_creation = !self.created_anew.contains(root);
        let node = self.nodes.get_mut(&key).ok_or_else(not_found)?;
        if !node.is_dir {
            return Err(io::Error::other("not a directory"));
        }
        if node.reparse.is_some() {
            return Err(io::Error::other("a link, not a directory"));
        }
        node.times.modified = times.modified;
        if keeps_creation {
            node.times.created = times.created;
        }
        node.attrs = node
            .attrs
            .without(Attrs::KEPT_BY_FOLDERS)
            .union(attrs.only(Attrs::KEPT_BY_FOLDERS));
        Ok(())
    }
    fn bin_room_impl(&mut self, path: &Path) -> io::Result<BinRoom> {
        let key = self
            .resolve(path)
            .and_then(|key| self.follow(key))
            .ok_or_else(not_found)?;
        let root = volume_of_key(&key);
        let state = match self.bins.get(root) {
            None => BinState::Missing,
            Some(bin) if !bin.on => BinState::Off,
            Some(bin) => BinState::Open {
                capacity: bin.capacity,
                held: self.used_bytes(&format!("{root}/{BIN}")),
            },
        };
        Ok(BinRoom {
            volume: self.volumes[root].id,
            state,
        })
    }
    fn recycle_impl(
        &mut self,
        items: &[RecycleItem],
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Recycled>, BinFault> {
        self.batches.push(items.len());
        let half = items.len().div_ceil(2);
        let mut results = Vec::new();
        let mut unstoppable = false;
        for (index, item) in items.iter().enumerate() {
            if self.cut_copy && index == half {
                return Err(BinFault::NotSent("the process died".to_string()));
            }
            if !unstoppable
                && results
                    .iter()
                    .any(|result| !matches!(result, Recycled::Done(_)))
            {
                results.push(Recycled::NotReached);
                continue;
            }
            if !go_on() {
                results.push(Recycled::NotReached);
                continue;
            }
            let key = self
                .resolve(&item.path)
                .filter(|key| self.nodes[key].identity == item.identity);
            let Some(key) = key else {
                results.push(Recycled::Stopped("it is another item now".to_string()));
                continue;
            };
            // Windows would delete these for good; the guard says no in its name.
            let bin = self.bins.get(volume_of_key(&key)).copied();
            let size = self.used_bytes(&key);
            if !bin.is_some_and(|bin| bin.on && size <= bin.capacity) {
                results.push(Recycled::Stopped("it would be permanent".to_string()));
                continue;
            }
            let trouble = normalize(&item.path)
                .and_then(|path| self.bin_trouble.remove(&path))
                .or(unstoppable.then_some(BinTrouble::DestroysTheRest));
            unstoppable |= trouble == Some(BinTrouble::DestroysTheRest);
            let unanswered = |ended| BinFault::Unknown {
                reason: "Windows stopped answering".to_string(),
                ended,
            };
            results.push(match trouble {
                None => Recycled::Done(self.move_to_bin(&key, &item.path)),
                Some(BinTrouble::Refuses) => Recycled::Refused("the file is in use".to_string()),
                Some(BinTrouble::Destroys | BinTrouble::DestroysTheRest) => {
                    let inside = format!("{key}/");
                    self.nodes
                        .retain(|other, _| *other != key && !other.starts_with(&inside));
                    Recycled::Unknown("Windows named no item in the bin".to_string())
                }
                Some(BinTrouble::FindsItRenamed) => {
                    self.move_subtree(&key, &format!("{key}~"));
                    Recycled::Stopped("another file has its name now".to_string())
                }
                Some(BinTrouble::FallsSilent { ended }) => {
                    if ended {
                        self.move_to_bin(&key, &item.path);
                    }
                    Recycled::NoAnswer {
                        reason: "Windows stopped answering".to_string(),
                        ended,
                    }
                }
                Some(BinTrouble::LiesAboutFailing) => {
                    self.move_to_bin(&key, &item.path);
                    Recycled::Refused("it failed".to_string())
                }
                Some(BinTrouble::LiesAboutNotStarting) => {
                    self.move_to_bin(&key, &item.path);
                    Recycled::NotReached
                }
                Some(BinTrouble::HangsBefore) => return Err(unanswered(true)),
                Some(BinTrouble::HangsAfter) => {
                    self.move_to_bin(&key, &item.path);
                    return Err(unanswered(true));
                }
                Some(BinTrouble::Lingers) => return Err(unanswered(false)),
            });
        }
        Ok(results)
    }
    fn find_recycled_impl(&mut self, item: &RecycleItem) -> io::Result<Option<BinTicket>> {
        let from = normalize(&item.path).ok_or_else(not_found)?;
        let root = volume_of_key(&from).to_string();
        self.same_drive(&root, item.identity.volume)?;
        let found = self.in_the_bin(&root).into_iter().find(|(name, original)| {
            self.nodes[&format!("{root}/{BIN}/{name}")].identity == item.identity
                && normalize(Path::new(original)).as_ref() == Some(&from)
        });
        Ok(found.map(|(payload, _)| BinTicket {
            identity: item.identity,
            original: item.path.clone(),
            deleted: self
                .nodes
                .get(&format!("{root}/{BIN}/{}", record_name(&payload)))
                .map(|record| record.times.created),
            payload,
        }))
    }
    /// The drive at `root` is there and is the one that is meant.
    fn same_drive(&self, root: &str, volume: VolumeId) -> io::Result<()> {
        match self.volumes.get(root) {
            None => Err(io::Error::other("its drive is not there")),
            Some(there) if there.id != volume => {
                Err(io::Error::other("another drive has its drive's letter now"))
            }
            Some(_) => Ok(()),
        }
    }
    /// The key of the ticket's item, while the bin holds it.
    fn payload_key(&self, ticket: &BinTicket) -> Option<String> {
        let original = normalize(&ticket.original)?;
        let key = format!("{}/{BIN}/{}", volume_of_key(&original), ticket.payload);
        (self.nodes.get(&key)?.identity == ticket.identity).then_some(key)
    }
    fn in_bin_impl(&mut self, ticket: &BinTicket) -> io::Result<bool> {
        let original = normalize(&ticket.original).ok_or_else(not_found)?;
        self.same_drive(volume_of_key(&original), ticket.identity.volume)?;
        Ok(self.payload_key(ticket).is_some())
    }
    fn restore_impl(&mut self, ticket: &BinTicket, to: &Path) -> io::Result<()> {
        let key = self.payload_key(ticket).ok_or_else(not_found)?;
        self.rename_noreplace_impl(Path::new(&key), to)
    }
    fn clear_record_impl(&mut self, ticket: &BinTicket) -> io::Result<()> {
        let original = normalize(&ticket.original).ok_or_else(not_found)?;
        let folder = format!("{}/{BIN}", volume_of_key(&original));
        if self
            .nodes
            .contains_key(&format!("{folder}/{}", ticket.payload))
        {
            return Err(io::Error::other("the bin still has an item of that name"));
        }
        let record = format!("{folder}/{}", record_name(&ticket.payload));
        let ours = self
            .nodes
            .get(&record)
            .is_some_and(|node| Some(node.times.created) == ticket.deleted);
        if ours {
            self.nodes.remove(&record);
        }
        Ok(())
    }
    fn journal_open_impl(&mut self, path: &Path) -> io::Result<()> {
        let key = normalize(path).ok_or_else(not_found)?;
        if self.journals.get(&key).is_some_and(|store| store.elsewhere) {
            return Err(journal_busy());
        }
        if self.journals.get(&key).is_some_and(|store| store.locked) {
            return Err(already_exists("journal already open"));
        }
        // A store whose lock died with a process re-opens; appends continue.
        self.journals.entry(key).or_default().locked = true;
        Ok(())
    }
    fn journal_append_impl(&mut self, path: &Path, line: &[u8]) -> io::Result<()> {
        self.journal_store_mut(path)?.pending.push(line.to_vec());
        Ok(())
    }
    fn journal_flush_impl(&mut self, path: &Path) -> io::Result<()> {
        let store = self.journal_store_mut(path)?;
        store.durable.append(&mut store.pending);
        self.journal_flushes += 1;
        Ok(())
    }
    fn journal_read_impl(&mut self, path: &Path) -> io::Result<Vec<Vec<u8>>> {
        let key = normalize(path).ok_or_else(not_found)?;
        let Some(store) = self.journals.get(&key) else {
            return Err(not_found());
        };
        // A same-process read sees the unflushed pending lines too. What was appended to a
        // line without its end is part of that line, as in a file.
        let bytes: Vec<u8> = store
            .durable
            .iter()
            .chain(&store.pending)
            .flatten()
            .copied()
            .collect();
        Ok(bytes
            .split_inclusive(|byte| *byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect())
    }
}
/// Every disk call, counted and guarded: faults fire before any mutation.
impl Bin for FakeFs {
    fn bin_room(&mut self, path: &Path) -> io::Result<BinRoom> {
        self.guarded(|fs| fs.bin_room_impl(path))
    }
    fn recycle(
        &mut self,
        items: &[RecycleItem],
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Recycled>, BinFault> {
        let mut answer = None;
        let sent = self.guarded(|fs| {
            answer = Some(fs.recycle_impl(items, go_on));
            Ok(())
        });
        // An injected failure hits before anything is sent.
        answer.unwrap_or_else(|| {
            let error = sent.expect_err("fake: the bin gave no answer");
            Err(BinFault::NotSent(error.to_string()))
        })
    }
    fn find_recycled(&mut self, item: &RecycleItem) -> io::Result<Option<BinTicket>> {
        self.guarded(|fs| fs.find_recycled_impl(item))
    }
    fn in_bin(&mut self, ticket: &BinTicket) -> io::Result<bool> {
        self.guarded(|fs| fs.in_bin_impl(ticket))
    }
    fn restore(&mut self, ticket: &BinTicket, to: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.restore_impl(ticket, to))
    }
    fn clear_record(&mut self, ticket: &BinTicket) -> io::Result<()> {
        self.guarded(|fs| fs.clear_record_impl(ticket))
    }
}

impl Fs for FakeFs {
    fn bin(&mut self) -> Option<&mut dyn Bin> {
        Some(self)
    }
    fn stat(&mut self, path: &Path) -> io::Result<FileInfo> {
        self.guarded(|fs| fs.stat_impl(path))
    }
    fn read_dir(&mut self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.guarded(|fs| fs.read_dir_impl(path))
    }
    fn volume(&mut self, path: &Path) -> io::Result<VolumeInfo> {
        self.guarded(|fs| fs.volume_impl(path))
    }
    fn final_path(&mut self, path: &Path) -> io::Result<PathBuf> {
        self.guarded(|fs| fs.final_path_impl(path))
    }
    fn fingerprint(&mut self, path: &Path) -> io::Result<ContentFingerprint> {
        self.guarded(|fs| fs.fingerprint_impl(path))
    }
    fn create_dir(&mut self, path: &Path) -> io::Result<Option<FileIdentity>> {
        self.guarded(|fs| fs.create_dir_impl(path))
    }
    fn copy_file(
        &mut self,
        source: &Path,
        destination: &Path,
        progress: &mut dyn CopyProgress,
    ) -> io::Result<()> {
        self.guarded(|fs| fs.copy_file_impl(source, destination, progress))
    }
    fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.rename_noreplace_impl(from, to))
    }
    /// Nobody here is done with a file in a moment, so there is nothing to wait for.
    fn rename_durably(&mut self, from: &Path, to: &Path, patience: Patience) -> io::Result<()> {
        self.patient_renames += usize::from(patience == Patience::ForAMoment);
        self.guarded(|fs| fs.rename_durably_impl(from, to))
    }
    fn flush(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.flush_impl(path))
    }
    fn hold(&mut self, path: &Path) -> io::Result<Hold> {
        self.guarded(|fs| fs.hold_impl(path, false))
    }
    fn hold_to_read(&mut self, path: &Path) -> io::Result<Hold> {
        self.guarded(|fs| fs.hold_impl(path, true))
    }
    fn remove_via(&mut self, hold: &Hold) -> io::Result<()> {
        self.guarded(|fs| fs.remove_via_impl(hold))
    }
    /// Not counted (releasing cannot fail); releasing an already-consumed hold —
    /// via [`Fs::remove_via`] or a crash — or releasing twice is a no-op.
    fn release_hold(&mut self, hold: Hold) {
        self.holds.retain(|h| h.id != hold.id);
    }
    fn remove_dir_if_empty(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.remove_dir_if_empty_impl(path))
    }
    fn set_dir_info(&mut self, path: &Path, times: Times, attrs: Attrs) -> io::Result<()> {
        self.guarded(|fs| fs.set_dir_info_impl(path, times, attrs))
    }
    fn journal_open(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.journal_open_impl(path))
    }
    fn adds_nothing(&mut self, partial: &Path, source: &Path) -> io::Result<bool> {
        self.guarded(|fs| fs.adds_nothing_impl(partial, source))
    }
    fn journal_claim(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.journal_claim_impl(path))
    }
    fn journal_append(&mut self, path: &Path, line: &[u8]) -> io::Result<()> {
        self.guarded(|fs| fs.journal_append_impl(path, line))
    }
    fn journal_flush(&mut self, path: &Path) -> io::Result<()> {
        self.guarded(|fs| fs.journal_flush_impl(path))
    }
    fn journal_read(&mut self, path: &Path) -> io::Result<Vec<Vec<u8>>> {
        self.guarded(|fs| fs.journal_read_impl(path))
    }
}

/// Normalize a path into the fake's canonical form: components joined with `/`;
/// prefixes stay their own first component, `.` and the root drop, `..` refuses.
fn normalize(path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return None,
            Component::RootDir | Component::CurDir => {}
            component => parts.push(component.as_os_str().to_string_lossy().into_owned()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Split a normalized path into its volume root and the rest of the path.
fn split_root(norm: &str) -> (&str, &str) {
    match norm.split_once('/') {
        Some((root, rest)) => (root, rest),
        None => (norm, ""),
    }
}

/// Split a normalized path into parent path and final component.
fn split_last(norm: &str) -> Option<(&str, &str)> {
    let idx = norm.rfind('/')?;
    Some((&norm[..idx], &norm[idx + 1..]))
}

/// The volume root a stored key or normalized path belongs to.
fn volume_of_key(key: &str) -> &str {
    match key.split_once('/') {
        Some((root, _)) => root,
        None => key,
    }
}

/// `None` exactly where the volume's identities cannot be compared.
fn visible_identity(identity: FileIdentity, caps: &VolumeCaps) -> Option<FileIdentity> {
    caps.identity_comparable.then_some(identity)
}

/// Absorb bytes into an FNV-1a 64-bit hash.
fn fnv_bytes(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(0x100_0000_01b3);
    }
}

/// The Recycle Bin's folder on every volume that has one.
const BIN: &str = "$Recycle.Bin";

/// The bin's own record of the item called `payload` there.
fn record_name(payload: &str) -> String {
    format!("$I{}", payload.strip_prefix("$R").unwrap_or(payload))
}

/// The error every absent path produces.
fn not_found() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "no such entry")
}

fn journal_busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        "another process owns the journal",
    )
}

fn already_exists(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message)
}

/// The normalized form a fixture path must have, panicking otherwise.
fn fixture_norm(path: &str) -> String {
    normalize(Path::new(path)).unwrap_or_else(|| panic!("fake fixture: unusable path {path:?}"))
}
