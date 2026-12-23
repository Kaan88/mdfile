//! Delete to the Recycle Bin with the real program as the helper process: the review's
//! gates 26 to 29 on a real disk, and who the helper listens to.
//!
//! Every item is one the test made, in a folder of its own, and leaves the bin again by
//! the test's own tickets. Some tests change the bin's settings on a volume made for that;
//! `spare_volume.rs` sees to it that it is no other.
#![cfg(windows)]

use mdfile_core::ops::recover::reconcile;
use mdfile_core::ops::run::{JobControl, RunAll};
use mdfile_core::ops::{
    Bin, BinState, BinTicket, ConflictChoice, Decisions, Engine, Flow, Fs, NotRecyclable, Outcome,
    Plan, Record, RecycleItem, Recycled, Refusal, Request, UndoOutcome, read_journal, undo,
};
use mdfile_win::ops::WinFs;
use mdfile_win::shell_host::protocol::{Item, Message};
use mdfile_win::shell_host::{ARGUMENT, ShellHost};
use spare_volume::SpareVolume;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "../../mdfile-win/src/ops/spare_volume.rs"]
mod spare_volume;

const PROGRAM: &str = env!("CARGO_BIN_EXE_mdfile");

fn helper() -> ShellHost {
    ShellHost::at(PathBuf::from(PROGRAM)).expect("cargo gives a full path")
}

fn disk() -> WinFs {
    WinFs::with_shell_host(helper())
}

/// A folder of the test's own with a journal folder in it.
struct Place {
    path: PathBuf,
}

impl Place {
    fn new(parent: &Path, tag: &str) -> Place {
        let path = parent.join(format!("mdfile_recycle_{}_{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("journals")).expect("a folder of our own");
        let path = WinFs::new().final_path(&path).expect("its real path");
        Place { path }
    }

    fn temp(tag: &str) -> Place {
        Place::new(&std::env::temp_dir(), tag)
    }

    fn write(&self, name: &str, content: &[u8]) -> PathBuf {
        // A `/` in the name would stay one in the path, and Windows writes no such paths.
        let path = name
            .split('/')
            .fold(self.path.clone(), |path, name| path.join(name));
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("make the folder");
        std::fs::write(&path, content).expect("write a file");
        path
    }

    fn journal(&self, n: usize) -> PathBuf {
        self.path.join("journals").join(format!("{n}.journal"))
    }

    /// Take one item of ours out of the bin again, to a place of its own.
    fn take_out(&self, ticket: &BinTicket) {
        let to = self.path.join(format!("out {}", ticket.payload));
        let mut fs = WinFs::new();
        if fs.restore(ticket, &to).is_ok() {
            let _ = fs.clear_record(ticket);
        }
    }

    fn retrieve(&self, items: &[RecycleItem]) {
        for item in items {
            if let Ok(Some(ticket)) = WinFs::new().find_recycled(item) {
                self.take_out(&ticket);
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut fs = WinFs::new();
        for n in 0..40 {
            for entry in read_journal(&mut fs, &self.journal(n)).unwrap_or_default() {
                if let Record::Recycled { ticket, .. } = entry.record {
                    self.take_out(&ticket);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn request(items: &[PathBuf]) -> Request {
    Request::Recycle {
        items: items.to_vec(),
    }
}

fn plan(fs: &mut WinFs, items: &[PathBuf]) -> Plan {
    Engine::new(fs)
        .plan(&request(items))
        .expect("planning works")
}

fn deleted(fs: &mut WinFs, items: &[PathBuf], journal: &Path) -> Outcome {
    Engine::new(fs)
        .execute_request(
            &request(items),
            &Decisions::default(),
            journal,
            Instant::now(),
            &mut RunAll,
        )
        .expect("the run ends by itself")
}

fn undone(fs: &mut WinFs, original: &Path, own: &Path) -> UndoOutcome {
    undo(fs, original, own, Instant::now()).expect("the undo runs")
}

fn item(path: &Path) -> RecycleItem {
    let info = WinFs::new().stat(path).expect("the item is there");
    RecycleItem {
        path: path.to_path_buf(),
        identity: info.identity.expect("this volume has identities"),
    }
}

fn send(fs: &mut WinFs, items: &[RecycleItem]) -> Vec<Recycled> {
    fs.recycle(items, &mut || true).expect("Windows answers")
}

/// Whether the item is at its place, and its ticket if it is in the bin.
fn whereabouts(item: &RecycleItem) -> (bool, Option<BinTicket>) {
    let mut fs = WinFs::new();
    let at_place = fs
        .stat(&item.path)
        .is_ok_and(|info| info.identity == Some(item.identity));
    (at_place, fs.find_recycled(item).expect("the bin reads"))
}

#[test]
fn one_helper_does_every_batch_and_ends_with_its_owner() {
    let place = Place::temp("whole");
    let mut items: Vec<PathBuf> = (0..20)
        .map(|n| place.write(&format!("many/{n}.txt"), format!("file {n}").as_bytes()))
        .collect();
    place.write("folder/in/deep.txt", b"deep");
    items.push(place.path.join("folder"));
    let mut fs = disk();
    assert_eq!(
        fs.shell_host_process(),
        None,
        "nothing runs before it is needed"
    );
    let outcome = deleted(&mut fs, &items, &place.journal(1));
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(outcome.recycled, 21);
    let first = fs.shell_host_process().expect("a helper");
    let file = place.write("later.txt", b"later");
    let outcome = deleted(&mut fs, &[file], &place.journal(2));
    assert!(outcome.completed, "{outcome:?}");
    assert_eq!(fs.shell_host_process(), Some(first));
    drop(fs);
    let listed = Command::new("tasklist")
        .args(["/NH", "/FI", &format!("PID eq {first}")])
        .output()
        .expect("tasklist runs");
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(!listed.contains("mdfile.exe"), "{listed}");

    // Undo needs no helper: the tickets say it all.
    let mut fs = disk();
    for (from, to) in [(2, 4), (1, 3)] {
        let back = undone(&mut fs, &place.journal(from), &place.journal(to));
        assert!(back.completed, "{back:?}");
    }
    assert_eq!(fs.shell_host_process(), None);
    for path in &items {
        assert!(path.exists(), "{}", path.display());
    }
    assert_eq!(
        std::fs::read(place.path.join("folder/in/deep.txt")).unwrap(),
        b"deep"
    );
}

/// What a copy or a move replaces goes to the bin through the same helper, and undo takes it
/// out again to its own name.
#[test]
fn a_replaced_file_goes_to_the_bin_and_comes_back() {
    let place = Place::temp("replaced");
    for (n, is_move) in [(1, false), (3, true)] {
        let new = place.write(&format!("new {n}/report.txt"), b"new");
        let old = place.write(&format!("old {n}/Report.TXT"), b"old");
        let folder = old.parent().expect("a folder").to_path_buf();
        let was = item(&old);
        let (sources, destination_dir) = (vec![new.clone()], folder.clone());
        let request = if is_move {
            Request::Move {
                sources,
                destination_dir,
            }
        } else {
            Request::Copy {
                sources,
                destination_dir,
            }
        };
        let decisions = Decisions {
            default: Some(ConflictChoice::Replace),
            ..Decisions::default()
        };
        let journal = place.journal(n);
        let mut fs = disk();
        let outcome = Engine::new(&mut fs)
            .execute_request(&request, &decisions, &journal, Instant::now(), &mut RunAll)
            .expect("the run ends by itself");
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!((outcome.replaced, outcome.recycled), (1, 1), "{outcome:?}");
        assert_eq!(new.exists(), !is_move);
        let names = |folder: &Path| -> Vec<_> {
            std::fs::read_dir(folder)
                .expect("the folder")
                .map(|entry| entry.expect("an entry").file_name())
                .collect()
        };
        assert_eq!(names(&folder), ["report.txt"]);
        assert_eq!(std::fs::read(&old).expect("the new file"), b"new");

        let back = undone(&mut fs, &journal, &place.journal(n + 1));
        assert!(back.completed, "{back:?}");
        assert_eq!(names(&folder), ["Report.TXT"]);
        assert_eq!(std::fs::read(&old).expect("the old file"), b"old");
        assert_eq!(item(&old).identity, was.identity);
        assert_eq!(std::fs::read(&new).expect("the new file"), b"new");
    }
}

/// Gate 28: the helper is ended at any moment, before, between and after the callbacks.
/// Every item is then at its place or in the bin, the outcome says which, nothing is sent
/// twice, and undo brings everything back.
#[test]
fn a_helper_ended_at_any_moment_loses_nothing() {
    // The first item goes alone and gets the time it needs. The 16 after it do not.
    const SENT: usize = 17;
    let files = |place: &Place| -> Vec<PathBuf> {
        (0..SENT)
            .map(|n| place.write(&format!("{n}/same.txt"), format!("file {n}").as_bytes()))
            .collect()
    };
    // How long the 16 take here, to cut inside that time.
    let whole = {
        let place = Place::temp("uncut");
        let items: Vec<RecycleItem> = files(&place).iter().map(|path| item(path)).collect();
        let mut fs = disk();
        send(&mut fs, &items[..1]);
        let started = Instant::now();
        send(&mut fs, &items[1..]);
        let whole = started.elapsed();
        place.retrieve(&items);
        whole
    };
    println!("16 items take {whole:?}");
    let mut cut_in_the_middle = 0;
    for round in 0..60 {
        // Every part of the time once, and then more until a cut fell between two items.
        if round > 12 && cut_in_the_middle > 0 {
            break;
        }
        let within = whole * (round % 13) / 12;
        let place = Place::temp(&format!("cut_{round}"));
        let paths = files(&place);
        let items: Vec<RecycleItem> = paths.iter().map(|path| item(path)).collect();
        let host = helper().answer_within(within).patient_for(1);
        let mut fs = WinFs::with_shell_host(host);
        let outcome = deleted(&mut fs, &paths, &place.journal(1));
        let found: Vec<_> = items.iter().map(whereabouts).collect();
        for (item, (at_place, ticket)) in items.iter().zip(&found) {
            assert!(
                *at_place != ticket.is_some(),
                "{within:?}: {} is at its place: {at_place}, in the bin: {ticket:?}",
                item.path.display()
            );
        }
        let in_bin = found.iter().filter(|(_, ticket)| ticket.is_some()).count();
        cut_in_the_middle += usize::from(in_bin > 1 && in_bin < SENT);
        println!("ended after {within:?}: {in_bin} of {SENT} were in the bin");
        assert_eq!(outcome.recycled, in_bin, "{within:?}: {outcome:?}");
        assert!(outcome.uncertain.is_empty(), "{within:?}: {outcome:?}");
        drop(fs);

        // Another process goes on with it, and a third takes it back.
        let mut fs = disk();
        let report = reconcile(&mut fs, &place.journal(1)).expect("the journal reads");
        let outcome = Engine::new(&mut fs)
            .resume(
                &report,
                &place.journal(2),
                &Decisions::default(),
                false,
                Instant::now(),
                &mut RunAll,
            )
            .expect("the resume runs");
        drop(fs);
        assert!(outcome.completed, "{within:?}: {outcome:?}");
        // Only what was still at its place was sent again.
        assert_eq!(outcome.recycled, SENT - in_bin, "{within:?}: {outcome:?}");
        let mut again: Vec<usize> = read_journal(&mut WinFs::new(), &place.journal(2))
            .expect("the journal reads")
            .into_iter()
            .filter_map(|entry| match entry.record {
                Record::RecycleIntent { step, .. } => Some(step),
                _ => None,
            })
            .collect();
        again.sort_unstable();
        let left: Vec<usize> = (0..SENT).filter(|n| found[*n].0).collect();
        assert_eq!(again, left, "{within:?}");
        assert!(paths.iter().all(|path| !path.exists()));
        let back = undone(&mut disk(), &place.journal(2), &place.journal(3));
        assert!(back.completed, "{within:?}: {back:?}");
        for (n, path) in paths.iter().enumerate() {
            assert_eq!(std::fs::read(path).unwrap(), format!("file {n}").as_bytes());
        }
    }
    println!("{cut_in_the_middle} runs were cut between two items");
    assert!(cut_in_the_middle > 0, "no cut fell between two items");
}

/// A cancel reaches the helper while it works on a batch: what it is at is finished, and the
/// rest of the batch stays. The first item goes alone, so only a run that ends with more than
/// one and fewer than all in the bin was stopped inside a batch.
#[test]
fn a_cancel_stops_the_helper_between_two_items() {
    const SENT: usize = 17;
    /// Says stop as soon as the second item is gone.
    struct Cancel(Vec<PathBuf>);
    impl JobControl for Cancel {
        fn flow(&mut self) -> Flow {
            let gone = self.0.iter().filter(|path| !path.exists()).count();
            if gone >= 2 {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }
    let place = Place::temp("cancel");
    // Folders with something in them, so that a batch takes longer than the time between two
    // looks.
    let paths: Vec<PathBuf> = (0..SENT)
        .map(|n| {
            for file in 0..60 {
                place.write(&format!("{n}/{file}.txt"), b"x");
            }
            place.path.join(n.to_string())
        })
        .collect();
    let items: Vec<RecycleItem> = paths.iter().map(|path| item(path)).collect();
    let mut stopped_inside = false;
    for round in 0..20 {
        let journals = (place.journal(2 * round), place.journal(2 * round + 1));
        let mut fs = disk();
        let outcome = Engine::new(&mut fs)
            .execute_request(
                &request(&paths),
                &Decisions::default(),
                &journals.0,
                Instant::now(),
                &mut Cancel(paths.clone()),
            )
            .expect("a cancel is no error");
        drop(fs);
        let found: Vec<_> = items.iter().map(whereabouts).collect();
        let in_bin = found.iter().filter(|(_, ticket)| ticket.is_some()).count();
        println!("cancelled once two were gone: {in_bin} of {SENT} went");
        let told_apart = found
            .iter()
            .all(|(there, ticket)| *there != ticket.is_some());
        let back = undone(&mut disk(), &journals.0, &journals.1);
        assert!(told_apart, "{found:?}");
        assert!(outcome.failed.is_empty(), "{outcome:?}");
        assert!(outcome.uncertain.is_empty(), "{outcome:?}");
        assert_eq!(outcome.recycled, in_bin);
        assert!(back.completed, "{back:?}");
        if in_bin > 1 && in_bin < SENT {
            assert!(outcome.cancelled && !outcome.completed, "{outcome:?}");
            stopped_inside = true;
            break;
        }
    }
    assert!(stopped_inside, "no cancel fell inside a batch");
}

#[test]
fn a_long_path_goes_through_the_helper_and_comes_back() {
    let place = Place::temp("long");
    let deep = format!("{0}/{0}/{0}/long.txt", "n".repeat(90));
    let long = place.write(&deep, b"a long path");
    let outcome = deleted(&mut disk(), std::slice::from_ref(&long), &place.journal(1));
    println!("a long path: {outcome:?}");
    assert!(outcome.completed, "{outcome:?}");
    let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
    assert_eq!(std::fs::read(&long).unwrap(), b"a long path");
}

// ---- who the helper listens to ---------------------------------------------------------

fn start(input: Stdio, output: Stdio) -> Child {
    Command::new(PROGRAM)
        .arg(ARGUMENT)
        .stdin(input)
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()
        .expect("the program starts")
}

/// The exit code, or a failure if it is still running after a while.
fn ended(child: &mut Child) -> Option<i32> {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if let Some(status) = child.try_wait().expect("the process answers") {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    panic!("the helper is still running");
}

fn is_ready(child: &mut Child) {
    let output = child.stdout.as_mut().expect("a pipe");
    let ready = Message::read(output).expect("a message");
    assert_eq!(
        ready,
        Some(Message::Ready {
            process: child.id()
        })
    );
}

#[test]
fn the_helper_ends_when_its_parent_closes_the_pipe() {
    let mut child = start(Stdio::piped(), Stdio::piped());
    is_ready(&mut child);
    drop(child.stdin.take());
    assert_eq!(ended(&mut child), Some(0));
}

#[test]
fn the_helper_ends_at_the_first_wrong_word() {
    for words in [
        &b"delete everything, please"[..],
        b"MDSH\x02\x00\x02\x00\x00\x00\x00\x00",
    ] {
        let mut child = start(Stdio::piped(), Stdio::piped());
        is_ready(&mut child);
        let input = child.stdin.as_mut().expect("a pipe");
        input.write_all(words).expect("it listens");
        assert_eq!(ended(&mut child), Some(3));
    }
}

/// A file of requests, or nothing at all, is not the parent.
#[test]
fn the_helper_takes_requests_from_a_pipe_of_its_parent_only() {
    let place = Place::temp("listens");
    let file = place.write("f.txt", b"stays");
    let wanted = item(&file);
    let request = Message::Recycle {
        id: 1,
        items: vec![Item {
            path: file.to_str().expect("text").encode_utf16().collect(),
            volume: wanted.identity.volume.0,
            file: wanted.identity.file,
        }],
    };
    let script = place.write("requests", &request.to_bytes().expect("a request"));
    let from_file = Stdio::from(std::fs::File::open(&script).expect("our file"));
    let mut child = start(from_file, Stdio::piped());
    assert_eq!(ended(&mut child), Some(2));
    let mut child = start(Stdio::null(), Stdio::piped());
    assert_eq!(ended(&mut child), Some(2));
    let to_file = std::fs::File::create(place.path.join("answers")).expect("our file");
    let mut child = start(Stdio::piped(), Stdio::from(to_file));
    assert_eq!(ended(&mut child), Some(2));

    // Somebody else's pipe: the shell in between is the parent, and this test made it.
    let mut child = Command::new("cmd")
        .args(["/C", PROGRAM, ARGUMENT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("cmd runs");
    let _ = child
        .stdin
        .take()
        .expect("a pipe")
        .write_all(&request.to_bytes().expect("a request"));
    assert_eq!(ended(&mut child), Some(2));
    assert!(whereabouts(&wanted).0, "it is where it was");
}

#[test]
fn the_helpers_argument_is_no_option_of_the_program() {
    let mut child = Command::new(PROGRAM)
        .args([ARGUMENT, "C:\\"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the program starts");
    assert_eq!(ended(&mut child), Some(2));
}

// ---- the bin's settings, on the volume made for these tests ------------------------------

/// Hand items to Windows with none of the engine's checks before it, as if every estimate
/// had been wrong. Only the helper's guard is left. Each item has to be at its place or in
/// the bin afterwards; what is in the bin is taken out again.
fn send_unchecked(place: &Place, paths: &[PathBuf], what: &str) {
    let items: Vec<RecycleItem> = paths.iter().map(|path| item(path)).collect();
    let mut fs = disk();
    let results = send(&mut fs, &items);
    println!("{what}: {results:?}");
    for (item, result) in items.iter().zip(&results) {
        let (at_place, ticket) = whereabouts(item);
        assert!(
            at_place != ticket.is_some(),
            "{what}: {} is at its place: {at_place}, in the bin: {ticket:?}, and Windows said \
             {result:?}",
            item.path.display()
        );
        assert_eq!(
            matches!(result, Recycled::Done(_)),
            ticket.is_some(),
            "{what}: {result:?}"
        );
    }
    for item in &items {
        if let (_, Some(ticket)) = whereabouts(item) {
            place.take_out(&ticket);
        }
    }
}

fn refusals(fs: &mut WinFs, items: &[PathBuf]) -> Vec<NotRecyclable> {
    plan(fs, items)
        .refused
        .into_iter()
        .map(|item| match item.refusal {
            Refusal::NotRecyclable(why) => why,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn nothing_is_deleted_for_good_where_the_bin_is_off() {
    let Some(volume) = SpareVolume::take("a bin that is off") else {
        return;
    };
    let place = Place::new(&volume.folder, "off");
    let file = place.write("f.txt", b"stays");
    place.write("folder/f.txt", b"stays");
    let items = [file, place.path.join("folder")];
    volume.set("NukeOnDelete", Some(1));
    assert_eq!(
        refusals(&mut disk(), &items),
        [NotRecyclable::BinOff, NotRecyclable::BinOff]
    );
    let outcome = deleted(&mut disk(), &items, &place.journal(1));
    assert_eq!((outcome.recycled, outcome.refused.len()), (0, 2));
    assert!(items.iter().all(|path| path.exists()));
    for path in items {
        send_unchecked(&place, &[path], "the bin is off");
    }
}

#[test]
fn nothing_is_deleted_for_good_when_the_bin_is_too_small() {
    let Some(volume) = SpareVolume::take("a bin that is too small") else {
        return;
    };
    let place = Place::new(&volume.folder, "small");
    volume.set("NukeOnDelete", Some(0));
    volume.set("MaxCapacity", Some(2));
    let large = place.write("large.bin", &vec![1; 3 << 20]);
    assert!(matches!(
        refusals(&mut disk(), std::slice::from_ref(&large))[..],
        [NotRecyclable::TooLarge { .. }]
    ));
    send_unchecked(&place, &[large], "larger than the bin");

    // Each fits, and all of them together do not.
    let parts: Vec<PathBuf> = (0..3)
        .map(|n| place.write(&format!("part {n}.bin"), &vec![n; 900 << 10]))
        .collect();
    assert!(matches!(
        refusals(&mut disk(), &parts)[..],
        [NotRecyclable::NoRoom { .. }]
    ));
    let outcome = deleted(&mut disk(), &parts, &place.journal(1));
    assert_eq!(
        (outcome.recycled, outcome.refused.len()),
        (2, 1),
        "{outcome:?}"
    );
    // What was in the bin already stays in it (gate 27: the room is gone by now).
    assert!(matches!(
        refusals(&mut disk(), std::slice::from_ref(&parts[2]))[..],
        [NotRecyclable::NoRoom { .. }]
    ));
    let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");

    // Sent all the same: the helper looks for itself, and what is in the bin stays there.
    let mut fs = disk();
    let items: Vec<RecycleItem> = parts.iter().map(|path| item(path)).collect();
    let results: Vec<Recycled> = items
        .iter()
        .flat_map(|item| send(&mut fs, std::slice::from_ref(item)))
        .collect();
    println!("a full bin: {results:?}");
    let found: Vec<bool> = items.iter().map(|item| whereabouts(item).0).collect();
    place.retrieve(&items);
    assert_eq!(found, [false, false, true]);
    assert!(matches!(
        results[2],
        Recycled::Stopped(_) | Recycled::Refused(_)
    ));
}

/// A volume that has no letter where the item is has its bin all the same.
#[test]
fn a_volume_mounted_in_a_folder_has_a_bin() {
    let Some(volume) = SpareVolume::take("a volume in a folder") else {
        return;
    };
    let Some(mounted) = volume.in_a_folder() else {
        return;
    };
    let place = Place::new(&mounted.work(), "mounted");
    assert!(
        place
            .path
            .starts_with(std::env::temp_dir().ancestors().last().expect("a root")),
        "{} is no path on the volume it is mounted in",
        place.path.display()
    );
    let path = place.write("f.txt", b"without a letter");
    let mut fs = disk();
    let room = fs.bin_room(&path).expect("the bin answers");
    assert!(matches!(room.state, BinState::Open { .. }), "{room:?}");
    assert_eq!(room.volume, item(&path).identity.volume);

    // It ends in one place or the other, and the outcome says which.
    let sent = item(&path);
    let outcome = deleted(&mut fs, std::slice::from_ref(&path), &place.journal(1));
    let (at_place, ticket) = whereabouts(&sent);
    println!("a volume in a folder: at its place: {at_place}, in the bin: {ticket:?}, {outcome:?}");
    assert!(at_place != ticket.is_some());
    assert_eq!(outcome.recycled, usize::from(ticket.is_some()));
    assert!(outcome.uncertain.is_empty());
    drop(fs);
    if !at_place {
        let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
        assert!(back.completed, "{back:?}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"without a letter");
}

#[test]
fn a_volume_whose_bin_was_never_set_up_works() {
    let Some(volume) = SpareVolume::take("a bin without settings") else {
        return;
    };
    volume.set("NukeOnDelete", None);
    volume.set("MaxCapacity", None);
    let place = Place::new(&volume.folder, "unset");
    let file = place.write("f.txt", b"on the other volume");
    send_unchecked(&place, std::slice::from_ref(&file), "no settings");
    let file = place.write("f.txt", b"once more");
    let outcome = deleted(&mut disk(), std::slice::from_ref(&file), &place.journal(1));
    assert!(outcome.completed, "{outcome:?}");
    let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
    assert_eq!(std::fs::read(&file).unwrap(), b"once more");
}
