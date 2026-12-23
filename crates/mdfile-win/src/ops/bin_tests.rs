//! The Recycle Bin of the real disk, with Windows' engine on a thread of the test and not
//! in the helper process; `crates/mdfile/tests/recycle.rs` runs the real helper.
//!
//! Every item these tests touch is one they made, in a folder of their own under the temp
//! directory. What is still in the bin when a test ends goes back to that folder, by the
//! tickets in the test's own journals, and is removed with it. Nothing else in the bin is
//! opened to be changed, and nothing here empties it.

use super::WinFs;
use super::bin::{Recycler, folder_of, recycled_here};
use super::fault::FaultFs;
use super::spare_volume::SpareVolume;
use super::testing::{Root, junction, seed_source_tree, settle, wide};
use crate::bin_record::{BinRecord, record_name};
use crate::shell_host::HostFault;
use crate::shell_host::protocol::{Answer, Item, State};
use crate::shell_host::recycle::How;
use mdfile_core::ops::bin::{Bin, BinFault, BinState, BinTicket, RecycleItem, Recycled};
use mdfile_core::ops::recover::{StepVerdict, reconcile};
use mdfile_core::ops::run::RunAll;
use mdfile_core::ops::{
    ContentFingerprint, Decisions, Engine, FileIdentity, FileInfo, Fs, Outcome, Record, Request,
    RunError, UndoOutcome, read_journal, undo,
};
use std::collections::BTreeMap;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY};

/// A folder of our own, and whatever its journals say went from it to the bin.
struct Place {
    root: Root,
}

impl Place {
    fn new(tag: &str) -> Place {
        Place::on(&std::env::temp_dir(), tag)
    }

    fn on(folder: &Path, tag: &str) -> Place {
        let root = Root::new(folder, &format!("bin_{tag}"));
        std::fs::create_dir(root.path.join("journals")).expect("a folder for journals");
        Place { root }
    }

    /// A `/` in the name would stay one in the path, and Windows writes no such paths.
    fn at(&self, name: &str) -> PathBuf {
        name.split('/')
            .fold(self.root.path.clone(), |path, name| path.join(name))
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.at(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("make the folder");
        std::fs::write(&path, content).expect("write a file");
        path
    }

    fn journal(&self, n: usize) -> PathBuf {
        self.at("journals").join(format!("{n}.journal"))
    }

    fn tickets(&self, n: usize) -> Vec<BinTicket> {
        let mut fs = WinFs::new();
        read_journal(&mut fs, &self.journal(n))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| match entry.record {
                Record::Recycled { ticket, .. } => Some(ticket),
                _ => None,
            })
            .collect()
    }
}

impl Place {
    /// Take these out of the bin again if they are in it, whatever the journals say.
    fn retrieve(&self, items: &[RecycleItem]) {
        let mut fs = WinFs::new();
        for item in items {
            if let Ok(Some(ticket)) = fs.find_recycled(item)
                && fs
                    .restore(&ticket, &self.at(&format!("out {}", ticket.payload)))
                    .is_ok()
            {
                let _ = fs.clear_record(&ticket);
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut fs = WinFs::new();
        for n in 0..10 {
            for (index, ticket) in self.tickets(n).into_iter().enumerate() {
                let to = self.at(&format!("left {n} {index}"));
                if fs.in_bin(&ticket).unwrap_or(false) && fs.restore(&ticket, &to).is_ok() {
                    let _ = fs.clear_record(&ticket);
                }
            }
        }
    }
}

/// The disk, with Windows asked from a thread of this process.
fn disk() -> WinFs {
    disk_with(How::Guarded)
}

fn disk_with(how: How) -> WinFs {
    let mut fs = WinFs::new();
    fs.recycler = Some(Recycler::Here(how));
    fs
}

/// Hand items to Windows without the engine.
fn handed(how: How, items: &[RecycleItem]) -> Vec<Recycled> {
    disk_with(how)
        .recycle(items, &mut || true)
        .expect("an answer")
}

fn scripted(answer: impl FnMut(&[Item]) -> Result<Vec<Answer>, HostFault> + 'static) -> WinFs {
    let mut fs = WinFs::new();
    fs.recycler = Some(Recycler::Scripted(Box::new(answer)));
    fs
}

fn delete(fs: &mut dyn Fs, items: &[&Path], journal: &Path) -> Result<Outcome, RunError> {
    let request = Request::Recycle {
        items: items.iter().map(|item| item.to_path_buf()).collect(),
    };
    Engine::new(fs).execute_request(
        &request,
        &Decisions::default(),
        journal,
        Instant::now(),
        &mut RunAll,
    )
}

fn deleted(fs: &mut dyn Fs, items: &[&Path], journal: &Path) -> Outcome {
    delete(fs, items, journal).expect("the run ends by itself")
}

fn undone(fs: &mut dyn Fs, original: &Path, own: &Path) -> UndoOutcome {
    undo(fs, original, own, Instant::now()).expect("the undo runs")
}

fn item(path: &Path) -> RecycleItem {
    let info = WinFs::new().stat(path).expect("the item is there");
    RecycleItem {
        path: path.to_path_buf(),
        identity: info.identity.expect("the temp volume has identities"),
    }
}

type Manifest = BTreeMap<PathBuf, (FileInfo, Option<ContentFingerprint>)>;

/// Everything at and below `path`: identities, sizes, streams, dates, attributes, content.
fn manifest(path: &Path) -> Manifest {
    fn add(fs: &mut WinFs, path: &Path, to: &mut Manifest) {
        let info = fs.stat(path).expect("an entry");
        let content = (!info.is_dir() && info.reparse.is_none())
            .then(|| fs.fingerprint(path).expect("its content"));
        let folder = info.is_dir() && info.reparse.is_none();
        to.insert(path.to_path_buf(), (info, content));
        if folder {
            for entry in fs.read_dir(path).expect("its entries") {
                add(fs, &path.join(&entry.name), to);
            }
        }
    }
    let mut manifest = Manifest::new();
    add(&mut WinFs::new(), path, &mut manifest);
    manifest
}

fn gone(path: &Path) -> bool {
    WinFs::new()
        .stat(path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// Where the identity is now, the place first and the bin second.
fn whereabouts(item: &RecycleItem) -> (bool, Option<BinTicket>) {
    let mut fs = WinFs::new();
    let at_place = fs
        .stat(&item.path)
        .is_ok_and(|info| info.identity == Some(item.identity));
    let ticket = fs.find_recycled(item).expect("the bin can be read");
    (at_place, ticket)
}

#[test]
fn every_kind_of_item_goes_to_the_bin_and_comes_back_whole() {
    let place = Place::new("kinds");
    let plain = place.write("plain.txt", "plain");
    let read_only = place.write("read only.txt", "read only");
    settle(&read_only, 1_600_000_000, FILE_ATTRIBUTE_READONLY);
    let hidden = place.write("hidden", "no extension");
    settle(&hidden, 1_600_000_100, FILE_ATTRIBUTE_HIDDEN);
    let unicode = place.write("ş \u{1F4C4} [1] %41.txt", "names");
    let empty = place.write("empty.txt", "");
    let tree = place.at("tree");
    seed_source_tree(&tree);
    let outside = place.write("outside/keep.txt", "not to be followed");
    junction(&tree.join("link"), outside.parent().expect("a folder"));

    let items = [&plain, &read_only, &hidden, &unicode, &empty, &tree];
    let before: Vec<Manifest> = items.iter().map(|path| manifest(path)).collect();
    let paths: Vec<&Path> = items.iter().map(|path| path.as_path()).collect();
    let mut fs = disk();
    let outcome = deleted(&mut fs, &paths, &place.journal(1));
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(outcome.recycled, items.len());

    let bin = folder_of(&plain);
    let tickets = place.tickets(1);
    assert_eq!(tickets.len(), items.len());
    for (path, ticket) in items.iter().zip(&tickets) {
        assert!(gone(path), "{}", path.display());
        assert_eq!(&&ticket.original, path);
        assert!(fs.in_bin(ticket).expect("the bin can be read"));
        // Windows' own record says the same, and a search finds the same ticket.
        let record = record_name(&ticket.payload).expect("a payload's name");
        let record = std::fs::read(bin.join(record)).expect("Windows wrote a record");
        let record = BinRecord::parse(&record).expect("a whole record");
        assert_eq!(Some(record.deleted), ticket.deleted);
        assert!(record.came_from(&wide(path)[..wide(path).len() - 1]));
        let item = RecycleItem {
            path: path.to_path_buf(),
            identity: ticket.identity,
        };
        assert_eq!(whereabouts(&item), (false, Some(ticket.clone())));
    }
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "not to be followed"
    );

    let back = undone(&mut fs, &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
    for (path, before) in items.iter().zip(before) {
        assert_eq!(manifest(path), before, "{}", path.display());
    }
    for ticket in tickets {
        let record = record_name(&ticket.payload).expect("a payload's name");
        assert!(gone(&bin.join(&ticket.payload)) && gone(&bin.join(record)));
    }
}

#[test]
fn an_item_with_a_long_path_goes_and_comes_back() {
    let place = Place::new("long");
    let deep = format!("{0}\\{0}\\{0}\\long.txt", "n".repeat(90));
    let long = place.write(&deep, "a long path");
    assert!(wide(&long).len() > 280);
    let before = manifest(&long);
    let outcome = deleted(&mut disk(), &[&long], &place.journal(1));
    // Whichever way it went, it is in one of the two places.
    let sent = RecycleItem {
        path: long.clone(),
        identity: before[&long].0.identity.expect("an identity"),
    };
    let (at_place, ticket) = whereabouts(&sent);
    println!("a long path: {outcome:?}; at its place: {at_place}, in the bin: {ticket:?}");
    assert!(at_place != ticket.is_some());
    if let Some(ticket) = ticket {
        let record = record_name(&ticket.payload).expect("a payload's name");
        let record = std::fs::read(folder_of(&long).join(record)).expect("a record");
        let record = BinRecord::parse(&record).expect("a whole record");
        let original = String::from_utf16_lossy(&record.original);
        println!("a long path: the record says {original}");
    }
    assert!(outcome.completed, "{outcome:?}");
    let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
    assert_eq!(manifest(&long), before);
}

#[test]
fn an_item_in_use_stays_and_the_others_go() {
    let place = Place::new("in_use");
    let files: Vec<PathBuf> = (0..5)
        .map(|n| place.write(&format!("{n}.txt"), &format!("file {n}")))
        .collect();
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&files[2])
        .expect("open one for ourselves");
    let paths: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    let outcome = deleted(&mut disk(), &paths, &place.journal(1));
    drop(open);
    assert_eq!(outcome.recycled, 4, "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
    assert_eq!(outcome.failed[0].path, files[2]);
    assert!(outcome.uncertain.is_empty(), "{outcome:?}");
    for (n, file) in files.iter().enumerate() {
        assert_eq!(gone(file), n != 2, "{n}");
    }
    let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
}

/// A folder with a file in use in it goes as a whole or stays as a whole.
#[test]
fn a_folder_is_never_taken_apart() {
    let place = Place::new("whole");
    for name in ["a.txt", "b.txt", "in/c.txt"] {
        place.write(&format!("folder/{name}"), name);
    }
    let folder = place.at("folder");
    let before = manifest(&folder);
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(folder.join("in/c.txt"))
        .expect("open one for ourselves");
    let outcome = deleted(&mut disk(), &[&folder], &place.journal(1));
    drop(open);
    if outcome.completed {
        let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
        assert!(back.completed, "{back:?}");
    } else {
        assert!(outcome.uncertain.is_empty(), "{outcome:?}");
    }
    assert_eq!(manifest(&folder), before);
}

#[test]
fn a_file_that_took_the_name_is_not_recycled() {
    let place = Place::new("exchanged");
    let file = place.write("f.txt", "the new one");
    let mut other = item(&file);
    other.identity.file ^= 1;
    let results = handed(How::Guarded, &[other]);
    assert!(
        matches!(&results[..], [Recycled::Stopped(_)]),
        "{results:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "the new one");
}

#[test]
fn an_unfit_name_ends_the_batch_and_nothing_is_guessed() {
    let place = Place::new("unfit");
    let first = place.write("first.txt", "1");
    let last = place.write("last.txt", "3");
    let dotted = RecycleItem {
        path: place.at("dotted."),
        ..item(&last)
    };
    let results = handed(How::Guarded, &[item(&first), dotted, item(&last)]);
    let [
        Recycled::Done(ticket),
        Recycled::Stopped(_),
        Recycled::NotReached,
    ] = &results[..]
    else {
        panic!("{results:?}");
    };
    assert!(!gone(&last));
    let mut fs = WinFs::new();
    fs.restore(ticket, &first).expect("back again");
    fs.clear_record(ticket).expect("its record too");
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "1");
}

/// Windows ties a saved page to its folder of pictures and moves the two together. Only what
/// was selected goes, whichever of them it is.
#[test]
fn a_saved_page_and_its_folder_go_one_by_one() {
    let place = Place::new("connected");
    let page = place.write("page.htm", "<img src=\"page_files/a.txt\">");
    let folder = place.at("page_files");
    let picture = place.write("page_files/a.txt", "a picture");
    for (n, (selected, other)) in [(&page, &folder), (&folder, &page)].into_iter().enumerate() {
        let before = manifest(other);
        let mut fs = disk();
        let outcome = deleted(&mut fs, &[selected], &place.journal(2 * n));
        assert!(outcome.completed, "{}: {outcome:?}", selected.display());
        assert!(gone(selected));
        assert_eq!(manifest(other), before, "{}", other.display());
        let back = undone(&mut fs, &place.journal(2 * n), &place.journal(2 * n + 1));
        assert!(back.completed, "{back:?}");
        assert!(!gone(&page) && !gone(&picture));
    }
}

/// An item is not "nowhere" because its drive is: that is said, and nothing else.
#[test]
fn a_drive_that_is_not_the_items_own_is_no_answer() {
    let place = Place::new("drive");
    let file = place.write("f.txt", "x");
    let mut stranger = item(&file);
    stranger.identity.volume.0 ^= 1;
    let mut fs = WinFs::new();
    let error = fs.find_recycled(&stranger).expect_err("another drive");
    assert!(error.to_string().contains("another drive"), "{error}");

    // SAFETY: a call without arguments.
    let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    let free = (b'D'..=b'Z')
        .rev()
        .find(|letter| drives & (1 << (letter - b'A')) == 0)
        .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
        .expect("a letter without a drive");
    let missing = RecycleItem {
        path: free.join("folder").join("f.txt"),
        ..item(&file)
    };
    let error = fs.find_recycled(&missing).expect_err("no drive");
    assert!(error.to_string().contains("not there"), "{error}");
    // The engine's own look, at an item that was never sent, says the same.
    let error = fs.stat(&missing.path).expect_err("no drive");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
    let error = fs.volume(&free).expect_err("no drive");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
}

// ---- what the helper says is only a claim ---------------------------------------------

#[test]
fn a_claim_that_the_disk_does_not_bear_out_is_no_ticket() {
    let place = Place::new("claims");
    let file = place.write("f.txt", "still here");
    let other = place.write("other.txt", "another file");
    let bin = folder_of(&file);
    let claims = [
        // Somewhere else, a place that is not there, one that is no payload's, and nothing.
        wide(&other),
        wide(&bin.join("$RMDFILE-not-there.txt")),
        wide(&bin.join("desktop.ini")),
        wide(&bin),
        vec![0],
    ];
    for (n, claim) in claims.into_iter().enumerate() {
        let claimed = claim[..claim.len() - 1].to_vec();
        let mut fs = scripted(move |items| {
            assert_eq!(items.len(), 1);
            Ok(vec![Answer {
                state: State::Recycled,
                code: 0,
                place: claimed.clone(),
            }])
        });
        let results = fs.recycle(&[item(&file)], &mut || true).expect("an answer");
        assert!(
            matches!(&results[..], [Recycled::Unknown(_)]),
            "{results:?}"
        );
        // The engine then sees that the file is where it was.
        let journal = place.at("journals").join(format!("claim {n}.journal"));
        let outcome = deleted(&mut fs, &[&file], &journal);
        assert_eq!(outcome.recycled, 0, "{outcome:?}");
        assert_eq!(outcome.failed.len(), 1);
        assert!(outcome.uncertain.is_empty());
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "still here");
}

/// Windows did it and the answer was lost: the item is found again by what it is.
#[test]
fn a_lost_answer_costs_nothing() {
    let place = Place::new("lost");
    let first = place.write("first.txt", "first");
    let file = place.write("f.txt", "alpha");
    let folder = place.at("tree");
    seed_source_tree(&folder);
    let before = (manifest(&file), manifest(&folder));
    let mut fs = scripted(|items| {
        let (answers, _) = recycled_here(items.to_vec(), How::Guarded, || true);
        // Windows wants to be asked again for the tree, which has a read-only file in it.
        // Its answer to that is lost too.
        for (item, answer) in items.iter().zip(&answers) {
            for _ in 0..8 {
                if answer.state != State::Failed || gone(&PathBuf::from(text_of(&item.path))) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
                recycled_here(vec![item.clone()], How::Guarded, || true);
            }
        }
        // The first item goes alone and is heard of. The two after it are not.
        if answers.len() == 1 {
            return Ok(answers);
        }
        Err(HostFault::Unknown {
            reason: "the answer was lost".to_string(),
            ended: true,
        })
    });
    let outcome = deleted(&mut fs, &[&first, &file, &folder], &place.journal(1));
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(place.tickets(1).len(), 3);
    let back = undone(&mut fs, &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
    assert_eq!((manifest(&file), manifest(&folder)), before);
}

/// The same with this process gone too: only the journal's intents are left.
#[test]
fn a_new_process_finds_what_the_old_one_never_heard_of() {
    // The process dies after its n-th call. The first one that leaves the items gone is the
    // call to the bin: it was made, and its answer is the last thing nobody wrote down.
    // Every round has files of its own.
    let (place, one, two) = (1..80)
        .find_map(|n| {
            let place = Place::new(&format!("fresh_{n}"));
            // It goes alone, before the two that this is about.
            let first = place.write("first.txt", "first");
            let one = place.write("one/same.txt", "one");
            let two = place.write("two/same.txt", "two");
            let items = [item(&first), item(&one), item(&two)];
            let mut fs = disk();
            let mut fault = FaultFs::new(&mut fs);
            fault.crash_at(n);
            let _ = delete(&mut fault, &[&first, &one, &two], &place.journal(1));
            if gone(&one) {
                return Some((place, one, two));
            }
            place.retrieve(&items);
            None
        })
        .expect("the bin is called");
    assert!(gone(&two));
    let cut = place.journal(1);

    let mut fs = disk();
    let found = reconcile(&mut fs, &cut).expect("the journal reads");
    assert!(!found.done_recorded);
    assert_eq!(found.tickets.len(), 3, "{found:?}");
    for step in &found.steps[1..] {
        assert_eq!(step.verdict, StepVerdict::CompleteSurvivor);
    }
    let outcome = Engine::new(&mut fs)
        .resume(
            &found,
            &place.journal(2),
            &Decisions::default(),
            false,
            Instant::now(),
            &mut RunAll,
        )
        .expect("the resume runs");
    assert!(outcome.completed, "{outcome:?}");
    // Two items of one name, the last one first, each to its own place (gate 29).
    let back = undone(&mut fs, &place.journal(2), &place.journal(3));
    assert!(back.completed, "{back:?}");
    assert_eq!(std::fs::read_to_string(&one).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(&two).unwrap(), "two");
}

/// The review's gate 1 for the bin, on the disk: every call fails once. Whatever happened,
/// each item is at its place or in the bin, the outcome says which, and an undo brings
/// everything back.
#[test]
fn a_failure_at_any_call_loses_nothing() {
    let mut calls = usize::MAX;
    let mut n = 0;
    while n < calls {
        n += 1;
        let place = Place::new("sweep");
        let file = place.write("f.txt", "alpha");
        let same = place.write("other/f.txt", "beta");
        let folder = place.at("folder");
        place.write("folder/in/deep.txt", "gamma");
        let all = [&file, &same, &folder];
        let items: Vec<RecycleItem> = all.iter().map(|path| item(path)).collect();
        let before: Vec<Manifest> = all.iter().map(|path| manifest(path)).collect();
        let mut fs = disk();
        let mut fault = FaultFs::new(&mut fs);
        fault.fail_at(n);
        let result = delete(&mut fault, &[&file, &same, &folder], &place.journal(1));
        // The last round is the one in which nothing failed.
        if fault.calls() < n {
            calls = n;
        }
        let outcome = match result {
            Ok(outcome) => Some(outcome),
            Err(RunError::Stopped(outcome)) => Some(*outcome),
            Err(_) => None,
        };
        let mut in_bin = 0;
        for item in &items {
            let (at_place, ticket) = whereabouts(item);
            assert!(
                at_place != ticket.is_some(),
                "n={n}: {}",
                item.path.display()
            );
            in_bin += usize::from(ticket.is_some());
        }
        match &outcome {
            Some(outcome) => assert_eq!(outcome.recycled, in_bin, "n={n}: {outcome:?}"),
            None => assert_eq!(in_bin, 0, "n={n}"),
        }
        if in_bin > 0 {
            let back = undone(&mut fs, &place.journal(1), &place.journal(2));
            assert!(back.completed, "n={n}: {back:?}");
        }
        let after: Vec<Manifest> = all.iter().map(|path| manifest(path)).collect();
        assert_eq!(after, before, "n={n}");
        assert!(n < 200, "the run never gets shorter than its faults");
    }
    assert!(calls > 10);
}

// ---- restoring ---------------------------------------------------------------------------

#[test]
fn nothing_is_restored_over_anything() {
    let place = Place::new("occupied");
    let file = place.write("f.txt", "the old one");
    let mut fs = disk();
    assert!(deleted(&mut fs, &[&file], &place.journal(1)).completed);
    place.write("f.txt", "the new one");
    let ticket = place.tickets(1).remove(0);
    let error = fs.restore(&ticket, &file).expect_err("the name is taken");
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    let back = undone(&mut fs, &place.journal(1), &place.journal(2));
    assert_eq!(back.restored, 0);
    assert_eq!(back.kept_reasons().len(), 1);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "the new one");
    assert!(fs.in_bin(&ticket).expect("the bin can be read"));
    // A folder in the way is not merged into either.
    std::fs::remove_file(&file).expect("our own file");
    std::fs::create_dir(&file).expect("a folder of that name");
    let error = fs.restore(&ticket, &file).expect_err("the name is taken");
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    // Another name is free.
    let beside = place.at("f (2).txt");
    fs.restore(&ticket, &beside).expect("another name");
    fs.clear_record(&ticket).expect("its record");
    assert_eq!(std::fs::read_to_string(&beside).unwrap(), "the old one");
}

#[test]
fn a_ticket_takes_its_own_item_and_clears_its_own_record() {
    let place = Place::new("own");
    let file = place.write("f.txt", "alpha");
    let mut fs = disk();
    assert!(deleted(&mut fs, &[&file], &place.journal(1)).completed);
    let ticket = place.tickets(1).remove(0);
    let record = folder_of(&file).join(record_name(&ticket.payload).expect("a payload"));

    let stranger = BinTicket {
        identity: FileIdentity {
            file: ticket.identity.file ^ 1,
            ..ticket.identity
        },
        ..ticket.clone()
    };
    assert!(!fs.in_bin(&stranger).expect("the bin can be read"));
    let error = fs.restore(&stranger, &file).expect_err("another item");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    let elsewhere = BinTicket {
        identity: FileIdentity {
            volume: mdfile_core::ops::VolumeId(ticket.identity.volume.0 ^ 1),
            ..ticket.identity
        },
        ..ticket.clone()
    };
    fs.in_bin(&elsewhere).expect_err("another drive");

    // The record stays while its item is there, and for a ticket that says otherwise.
    fs.clear_record(&ticket).expect_err("its item is there");
    fs.restore(&ticket, &file).expect("back again");
    for other in [
        BinTicket {
            deleted: ticket.deleted.map(|time| time + 1),
            ..ticket.clone()
        },
        BinTicket {
            original: place.at("other.txt"),
            ..ticket.clone()
        },
    ] {
        fs.clear_record(&other).expect_err("another item's record");
        assert!(record.exists());
    }
    fs.clear_record(&ticket).expect("its own record");
    assert!(!record.exists());
    fs.clear_record(&ticket).expect("once more changes nothing");
}

/// A write through another hard link reaches the file in the bin (gate 13).
#[test]
fn a_change_through_another_name_comes_back_and_is_reported() {
    let place = Place::new("alias");
    let file = place.write("f.txt", "before");
    let alias = place.at("alias.txt");
    std::fs::hard_link(&file, &alias).expect("a second name");
    settle(&file, 1_600_000_000, 0);
    let mut fs = disk();
    let outcome = deleted(&mut fs, &[&file], &place.journal(1));
    assert!(outcome.completed, "{outcome:?}");
    std::fs::write(&alias, "after").expect("write through the other name");
    let back = undone(&mut fs, &place.journal(1), &place.journal(2));
    assert_eq!(back.restored, 1, "{back:?}");
    assert_eq!(back.losses.len(), 1, "{back:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "after");
    assert_eq!(item(&file).identity, item(&alias).identity);
}

// ---- the bin itself ------------------------------------------------------------------------

#[test]
fn the_bin_says_what_it_holds() {
    let place = Place::new("room");
    let file = place.write("f.txt", &"x".repeat(100_000));
    let mut fs = disk();
    let mut held = || match fs.bin_room(&place.root.path).expect("the bin answers") {
        room if room.volume != item(&place.root.path).identity.volume => panic!("{room:?}"),
        room => match room.state {
            BinState::Open { capacity, held } => {
                assert!(capacity > 0);
                held
            }
            other => panic!("the temp volume's bin is {other:?}"),
        },
    };
    let before = held();
    assert!(deleted(&mut disk(), &[&file], &place.journal(1)).completed);
    // Other tests come and go in the same bin, all of them with less than this.
    assert!(held() >= before.saturating_sub(50_000) + 100_000);
}

#[test]
fn a_volume_without_identities_is_not_guessed_at() {
    let Some(fat) = std::env::var_os("MDFILE_TEST_FAT_VOLUME") else {
        eprintln!("skipping the bin of a FAT volume: MDFILE_TEST_FAT_VOLUME names none");
        return;
    };
    let root = Root::new(Path::new(&fat), "bin_fat");
    let file = root.path.join("f.txt");
    std::fs::write(&file, "fat").expect("a file");
    let journal = std::env::temp_dir().join(format!("mdfile-bin-fat-{}", std::process::id()));
    let outcome = deleted(&mut disk(), &[&file], &journal);
    let _ = std::fs::remove_file(&journal);
    assert_eq!(outcome.recycled, 0);
    assert_eq!(outcome.refused.len(), 1, "{outcome:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fat");
}

#[test]
fn a_batch_over_the_limit_is_not_sent() {
    let place = Place::new("limit");
    let file = place.write("f.txt", "x");
    let mut fs = scripted(|_| panic!("nothing is to be sent"));
    let items = vec![item(&file); mdfile_core::ops::MAX_BATCH + 1];
    assert!(matches!(
        fs.recycle(&items, &mut || true),
        Err(BinFault::NotSent(_))
    ));
}

// ---- what Windows itself does ------------------------------------------------------------

/// One thing after another that a folder can have in it, so that a refusal has a name.
#[test]
fn a_folder_goes_whatever_is_in_it() {
    type Make = fn(&Path);
    let cases: [(&str, Make); 9] = [
        ("dates", |folder| {
            settle(&folder.join("a.txt"), 1_600_000_000, 0)
        }),
        ("a read-only file", |folder| {
            settle(
                &folder.join("a.txt"),
                1_600_000_000,
                FILE_ATTRIBUTE_READONLY,
            );
        }),
        ("a read-only folder", |folder| {
            settle(&folder.join("in"), 1_600_000_000, FILE_ATTRIBUTE_READONLY);
        }),
        ("a hidden folder", |folder| {
            settle(&folder.join("in"), 1_600_000_000, FILE_ATTRIBUTE_HIDDEN);
        }),
        ("a stream", |folder| {
            std::fs::write(folder.join("a.txt:extra"), "more").expect("a stream");
        }),
        ("a stream further in", |folder| {
            std::fs::write(folder.join("in").join("b.txt:extra"), "more").expect("a stream");
        }),
        ("an empty folder", |folder| {
            std::fs::create_dir(folder.join("empty")).expect("a folder");
        }),
        // To a folder of the test's own: if Windows ever followed it, nothing else may go.
        ("a junction", |folder| {
            let target = folder.with_file_name("behind the junction");
            std::fs::create_dir(&target).expect("a folder");
            std::fs::write(target.join("stays.txt"), "stays").expect("a file in it");
            junction(&folder.join("link"), &target);
        }),
        ("all the fixture has", |folder| seed_source_tree(folder)),
    ];
    let mut stayed = Vec::new();
    for (n, (what, make)) in cases.into_iter().enumerate() {
        let place = Place::new(&format!("has_{n}"));
        place.write("folder/a.txt", "a");
        place.write("folder/in/b.txt", "b");
        let folder = place.at("folder");
        make(&folder);
        let before = manifest(&folder);
        let started = Instant::now();
        let outcome = deleted(&mut disk(), &[&folder], &place.journal(1));
        println!(
            "a folder with {what}: {} in {:?}",
            outcome.completed,
            started.elapsed()
        );
        if outcome.completed {
            let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
            assert!(back.completed, "{what}: {back:?}");
        } else {
            stayed.push((what, outcome.failed));
        }
        let behind = place.at("behind the junction/stays.txt");
        assert_eq!(gone(&behind), what != "a junction", "the link was followed");
        // It went as a whole or stays as a whole.
        assert_eq!(manifest(&folder), before, "{what}");
    }
    assert!(stayed.is_empty(), "{stayed:#?}");
}

/// Windows says no to a folder with a read-only file in it, and yes when it is asked again.
/// This finds out when, with nothing of ours in between, and that each no leaves it whole.
#[test]
fn a_folder_with_a_read_only_file_is_taken_when_windows_is_asked_again() {
    use std::time::Duration;
    for (n, (what, wait, pause)) in [
        ("at once, then at once", 0, 0),
        ("at once, then every half second", 0, 500),
        ("after two seconds, then at once", 2_000, 0),
    ]
    .into_iter()
    .enumerate()
    {
        let place = Place::new(&format!("asked_{n}"));
        let file = place.write("folder/a.txt", "a");
        settle(&file, 1_600_000_000, FILE_ATTRIBUTE_READONLY);
        let folder = place.at("folder");
        let sent = item(&folder);
        let asked = Item {
            path: wide(&folder)[..wide(&folder).len() - 1].to_vec(),
            volume: sent.identity.volume.0,
            file: sent.identity.file,
        };
        std::thread::sleep(Duration::from_millis(wait));
        let mut refusals = 0;
        for _ in 0..8 {
            let before = manifest(&folder);
            let (answers, _) = recycled_here(vec![asked.clone()], How::Guarded, || true);
            if answers[0].state == State::Recycled {
                break;
            }
            assert_eq!(manifest(&folder), before);
            refusals += 1;
            std::thread::sleep(Duration::from_millis(pause));
        }
        println!("asked {what}: refused {refusals} times");
        let (at_place, ticket) = whereabouts(&sent);
        place.retrieve(&[sent]);
        assert!(!at_place && ticket.is_some(), "{what}");
    }
}

/// A folder with thousands of files goes as one, and the wait for it hears that it moves.
#[test]
fn a_large_folder_goes_and_is_heard_of_meanwhile() {
    let place = Place::new("large");
    for folder in 0..40 {
        for file in 0..500 {
            place.write(&format!("folder/{folder}/{file}.txt"), "x");
        }
    }
    let folder = place.at("folder");
    let sent = item(&folder);
    let asked = Item {
        path: wide(&folder)[..wide(&folder).len() - 1].to_vec(),
        volume: sent.identity.volume.0,
        file: sent.identity.file,
    };
    let started = Instant::now();
    let (answers, moves) = recycled_here(vec![asked], How::Guarded, || true);
    let whole = started.elapsed();
    // Ours: one for each folder that is listed and for each entry that is opened.
    let ours = 41 + 40 + 20_000;
    let (first, last) = (moves.first().copied(), moves.last().copied());
    let gaps = moves.windows(2).map(|two| two[1] - two[0]);
    let after = last.map(|last| whole.saturating_sub(last));
    println!(
        "20,000 files in 40 folders: {:?} in {whole:?}; {} signs of life, {ours} of them our \
         own; the first after {first:?}, the last {after:?} before the end, and between two at \
         most {:?}",
        answers[0].state,
        moves.len(),
        gaps.max()
    );
    let late: Vec<_> = moves.iter().rev().take(5).rev().collect();
    println!("the last five came at {late:?}");
    let (at_place, ticket) = whereabouts(&sent);
    assert!(!at_place && ticket.is_some());
    place.retrieve(&[sent]);
    assert!(moves.len() >= ours, "{}", moves.len());
}

/// A cancel that comes while an item is measured keeps that item. Asked before and after each.
#[test]
fn a_cancel_while_an_item_is_measured_keeps_it() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (allowed, went) in [(4, 2), (3, 1), (2, 1), (1, 0), (0, 0)] {
        let place = Place::new(&format!("cancelled_{allowed}"));
        let sent = [
            item(&place.write("f.txt", "a file")),
            {
                place.write("folder/in/f.txt", "a folder");
                item(&place.at("folder"))
            },
            item(&place.write("last.txt", "never its turn")),
        ];
        let asked = sent
            .iter()
            .map(|item| Item {
                path: wide(&item.path)[..wide(&item.path).len() - 1].to_vec(),
                volume: item.identity.volume.0,
                file: item.identity.file,
            })
            .collect();
        let looks = AtomicUsize::new(0);
        let go_on = move || looks.fetch_add(1, Ordering::Relaxed) < allowed;
        let (answers, _) = recycled_here(asked, How::Guarded, go_on);
        let found: Vec<_> = sent.iter().map(whereabouts).collect();
        place.retrieve(&sent);
        for (n, (answer, (at_place, ticket))) in answers.iter().zip(&found).enumerate() {
            assert_eq!(*at_place, n >= went, "{allowed}, {n}: {answer:?}");
            assert_eq!(ticket.is_some(), n < went, "{allowed}, {n}: {answer:?}");
            let state = if n < went {
                State::Recycled
            } else {
                State::NotReached
            };
            assert_eq!(answer.state, state, "{allowed}, {n}: {answers:?}");
        }
    }
}

/// Asking again for a refused folder goes wrong. What was said about the others stands, and
/// only the folder's own answer is missing.
#[test]
fn what_arrived_before_a_lost_answer_is_not_lost_with_it() {
    const DENIED: i32 = 0x8027_0021_u32 as i32;
    let not_sent = HostFault::NotSent("no helper".to_string());
    let unknown = |ended| HostFault::Unknown {
        reason: "no answer".to_string(),
        ended,
    };
    for (n, fault) in [not_sent, unknown(true), unknown(false)]
        .into_iter()
        .enumerate()
    {
        let place = Place::new(&format!("faults_{n}"));
        let first = place.write("first.txt", "first");
        let second = place.write("second.txt", "second");
        place.write("folder/f.txt", "in a folder");
        let folder = place.at("folder");
        let last = place.write("last.txt", "last");
        let (refused, silence) = (item(&folder).identity.file, fault.clone());
        let mut fs = scripted(move |items| {
            if items.len() == 1 && items[0].file == refused {
                return Err(silence.clone());
            }
            let before = items.iter().take_while(|item| item.file != refused).count();
            let (mut answers, _) = recycled_here(items[..before].to_vec(), How::Guarded, || true);
            for n in before..items.len() {
                let (state, code) = if n == before {
                    (State::Failed, DENIED)
                } else {
                    (State::NotReached, DENIED)
                };
                answers.push(Answer {
                    state,
                    code,
                    place: Vec::new(),
                });
            }
            Ok(answers)
        });
        let outcome = deleted(
            &mut fs,
            &[&first, &second, &folder, &last],
            &place.journal(1),
        );
        // Whoever is not certain to be gone may still have the folder.
        let lingers = matches!(fault, HostFault::Unknown { ended: false, .. });
        let sent = matches!(fault, HostFault::NotSent(_));
        assert_eq!(
            outcome.recycled,
            2 + usize::from(sent),
            "{fault:?}: {outcome:?}"
        );
        assert_eq!(outcome.uncertain.len(), usize::from(lingers), "{outcome:?}");
        assert!(gone(&first) && gone(&second) && !gone(&folder));
        assert_eq!(gone(&last), sent, "nothing goes after a silence");
        assert_eq!(place.tickets(1).len(), outcome.recycled);
        let back = undone(&mut fs, &place.journal(1), &place.journal(2));
        assert_eq!(back.restored, outcome.recycled, "{back:?}");
        assert_eq!(back.completed, !lingers, "{back:?}");
        assert!(!gone(&first) && !gone(&second) && !gone(&last));
    }
}

/// The control for `a_saved_page_and_its_folder_go_one_by_one`: without the flag Windows
/// ties the two together.
#[test]
fn without_the_flag_a_saved_page_takes_its_folder_along() {
    let place = Place::new("tied");
    let page = place.write("page.htm", "<img src=\"page_files/a.txt\">");
    place.write("page_files/a.txt", "a picture");
    let items = [item(&page), item(&place.at("page_files"))];
    let results = handed(How::Connected, &items[..1]);
    let found: Vec<bool> = items.iter().map(|item| whereabouts(item).0).collect();
    println!("connected: {results:?}; at their places, page and folder: {found:?}");
    place.retrieve(&items);
    // The page is reported, and of the folder nobody hears.
    assert_eq!(found, [false, false]);
}

fn text_of(path: &[u16]) -> String {
    String::from_utf16(path).expect("the tests' names are text")
}

fn sized(place: &Place, name: &str, bytes: u64) -> RecycleItem {
    item(&place.write(name, &"x".repeat(bytes as usize)))
}

const MB: u64 = 1 << 20;

/// What the guard in the helper is for. Windows says that it will recycle the item, deletes
/// it for good because it is larger than the bin, and reports success. The error that the
/// helper answers with keeps the next one from going the same way.
#[test]
fn windows_deletes_what_is_larger_than_the_bin_and_stops_when_told() {
    let Some(volume) = SpareVolume::take("what Windows does with an oversized item") else {
        return;
    };
    volume.set("NukeOnDelete", Some(0));
    volume.set("MaxCapacity", Some(2));
    let place = Place::on(&volume.folder, "oversized");
    let items = [
        sized(&place, "small 0.bin", 10),
        sized(&place, "large.bin", 3 * MB),
        sized(&place, "small 1.bin", 10),
        sized(&place, "small 2.bin", 10),
    ];
    let results = handed(How::Unmeasured, &items);
    let found: Vec<_> = items
        .iter()
        .map(|item| {
            let (at_place, ticket) = whereabouts(item);
            (at_place, ticket.is_some())
        })
        .collect();
    println!("small, oversized, small, small, unmeasured: {results:?}");
    println!("at its place, in the bin: {found:?}");
    place.retrieve(&items);
    assert_eq!(found[0], (false, true), "the bin works");
    assert_eq!(
        found[1],
        (false, false),
        "Windows has learned to say so in advance"
    );
    assert!(matches!(results[1], Recycled::Unknown(_)), "{results:?}");
    assert_eq!(found[2..], [(true, false), (true, false)], "it went on");

    // With the guard nothing of the kind happens, and the ones after it are only not reached.
    let items = [
        sized(&place, "small 3.bin", 10),
        sized(&place, "large 2.bin", 3 * MB),
        sized(&place, "small 4.bin", 10),
    ];
    let results = handed(How::Guarded, &items);
    let found: Vec<_> = items.iter().map(|item| whereabouts(item).0).collect();
    place.retrieve(&items);
    println!("the same with the guard: {results:?}");
    assert_eq!(found, [false, true, true], "{results:?}");
    assert!(
        matches!(results[1], Recycled::Stopped(_) | Recycled::Refused(_)),
        "{results:?}"
    );
}

/// Where Windows draws the line, and that ours is well before it.
#[test]
fn nothing_that_mdfile_lets_through_is_over_windows_limit() {
    let Some(volume) = SpareVolume::take("how large an item the bin takes") else {
        return;
    };
    volume.set("NukeOnDelete", Some(0));
    volume.set("MaxCapacity", Some(2));
    let place = Place::on(&volume.folder, "limit");
    let ours = 2 * MB - 2 * MB / 64;
    for size in [
        ours,
        2 * MB - 4096,
        2 * MB - 1,
        2 * MB,
        2 * MB + 1,
        2 * MB + 4096,
    ] {
        let one = sized(&place, "one.bin", size);
        let results = handed(How::Unmeasured, std::slice::from_ref(&one));
        let (at_place, ticket) = whereabouts(&one);
        println!(
            "{size} bytes, a bin of 2 MB: at its place: {at_place}, in the bin: {}, {results:?}",
            ticket.is_some()
        );
        if size == ours {
            assert!(ticket.is_some(), "the largest that mdfile sends");
        }
        place.retrieve(&[one]);
        // The same size with the guard: it goes to the bin or it stays.
        let one = sized(&place, "one.bin", size);
        let results = handed(How::Guarded, std::slice::from_ref(&one));
        let (at_place, ticket) = whereabouts(&one);
        assert!(at_place != ticket.is_some(), "{size}: {results:?}");
        assert_eq!(ticket.is_some(), size == ours, "{size}: {results:?}");
        place.retrieve(&[one]);
        let _ = std::fs::remove_file(place.at("one.bin"));
    }
}

/// How Windows counts a folder against its bin is not known. This says so for one that is
/// larger on the disk than its content, one whose size is in a stream, and one on each side of
/// the line; and whatever it does, the guard keeps back all that Windows would destroy.
#[test]
fn no_folder_that_mdfile_lets_through_is_over_windows_limit() {
    let Some(volume) = SpareVolume::take("how large a folder the bin takes") else {
        return;
    };
    volume.set("NukeOnDelete", Some(0));
    volume.set("MaxCapacity", Some(2));
    let place = Place::on(&volume.folder, "folders");
    type Make = fn(&Path);
    fn fill(folder: &Path, files: usize, bytes: usize) {
        for n in 0..files {
            std::fs::write(folder.join(format!("{n}.bin")), vec![b'x'; bytes]).expect("a file");
        }
    }
    let cases: [(&str, bool, Make); 5] = [
        ("8 files, just under our limit", true, |folder| {
            fill(folder, 8, 240 << 10)
        }),
        ("8 files, just over the bin", false, |folder| {
            fill(folder, 8, 260 << 10)
        }),
        (
            "700 files of 1,000 bytes, 2.7 MB on the disk",
            false,
            |folder| fill(folder, 700, 1_000),
        ),
        ("a file with 3 MB in a stream", false, |folder| {
            fill(folder, 1, 10);
            std::fs::write(folder.join("0.bin:extra"), vec![b'x'; 3 << 20]).expect("a stream");
        }),
        ("3 MB in a stream of the folder itself", false, |folder| {
            let stream = format!("{}:extra", folder.display());
            std::fs::write(stream, vec![b'x'; 3 << 20]).expect("a stream");
        }),
    ];
    let mut wrong = Vec::new();
    for (n, (what, fits, make)) in cases.into_iter().enumerate() {
        for how in [How::Unmeasured, How::Guarded] {
            let folder = place.at(&format!("{n} {how:?}"));
            std::fs::create_dir(&folder).expect("a folder");
            make(&folder);
            let sent = item(&folder);
            let results = handed(how, std::slice::from_ref(&sent));
            let (at_place, ticket) = whereabouts(&sent);
            println!(
                "a bin of 2 MB, {what}, {how:?}: at its place: {at_place}, in the bin: {}, \
                 {results:?}",
                ticket.is_some()
            );
            // Without the guard Windows may do as it likes with the ones that do not fit.
            let safe = at_place != ticket.is_some();
            if (how == How::Guarded || fits) && (!safe || ticket.is_some() != fits) {
                wrong.push(format!("{what}, {how:?}: {results:?}"));
            }
            place.retrieve(&[sent]);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What Windows does with what is in a full bin. Every item is this test's own.
#[test]
fn what_windows_does_when_the_bin_is_full() {
    let Some(volume) = SpareVolume::take("a full bin") else {
        return;
    };
    volume.set("NukeOnDelete", Some(0));
    volume.set("MaxCapacity", Some(2));
    let place = Place::on(&volume.folder, "full");
    let items: Vec<RecycleItem> = (0..4)
        .map(|n| sized(&place, &format!("part {n}.bin"), 900 << 10))
        .collect();
    for item in &items {
        let results = handed(How::Unmeasured, std::slice::from_ref(item));
        let in_bin: Vec<bool> = items
            .iter()
            .map(|item| whereabouts(item).1.is_some())
            .collect();
        println!("900 KB more into a bin of 2 MB: {results:?}; in the bin: {in_bin:?}");
    }
    // Emptying takes Windows a moment, if it does.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let (at_place, ticket) = whereabouts(&items[3]);
    let left: Vec<bool> = items
        .iter()
        .map(|item| whereabouts(item).1.is_some())
        .collect();
    println!("a while later, in the bin: {left:?}");
    place.retrieve(&items);
    assert!(at_place != ticket.is_some(), "the one just sent is safe");
}

/// A file that somebody is writing to could outgrow the bin on its way there.
#[test]
fn a_file_that_is_being_written_stays() {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let place = Place::new("written");
    let file = place.write("log.txt", "so far");
    let writer = std::fs::OpenOptions::new()
        .append(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&file)
        .expect("a writer that lets others delete");
    let outcome = deleted(&mut disk(), &[&file], &place.journal(1));
    assert_eq!(outcome.recycled, 0, "{outcome:?}");
    assert_eq!(outcome.failed[0].reason, "another program has it open");
    assert!(!gone(&file));
    drop(writer);
    // A reader is no trouble.
    let reader = std::fs::File::open(&file).expect("a reader");
    let outcome = deleted(&mut disk(), &[&file], &place.journal(2));
    assert!(outcome.completed, "{outcome:?}");
    drop(reader);
    let back = undone(&mut disk(), &place.journal(2), &place.journal(3));
    assert!(back.completed, "{back:?}");
}
