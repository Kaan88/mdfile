//! Delete to the Recycle Bin with the real program as the helper process: the review's
//! gates 26 to 29 on a real disk, and who the helper listens to.
//!
//! Every item is one the test made, in a folder of its own, and leaves the bin again by
//! the test's own tickets. The settings that some tests change are those of the volume
//! that `MDFILE_TEST_SECOND_VOLUME` names, which is there for that; they are put back.
#![cfg(windows)]

use mdfile_core::ops::recover::reconcile;
use mdfile_core::ops::run::RunAll;
use mdfile_core::ops::{
    Bin, BinState, BinTicket, Decisions, Engine, Fs, NotRecyclable, Outcome, Plan, Record,
    RecycleItem, Recycled, Refusal, Request, UndoOutcome, read_journal, undo,
};
use mdfile_win::ops::WinFs;
use mdfile_win::shell_host::protocol::{Item, Message};
use mdfile_win::shell_host::{ARGUMENT, ShellHost};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
        let path = self.path.join(name);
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
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut fs = WinFs::new();
        for n in 0..10 {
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

/// Gate 28: the helper is ended at any moment, before, between and after the callbacks.
/// Every item is then at its place or in the bin, the outcome says which, nothing is sent
/// twice, and undo brings everything back.
#[test]
fn a_helper_ended_at_any_moment_loses_nothing() {
    let mut cut_in_the_middle = 0;
    for millis in [0, 1, 2, 5, 10, 15, 20, 30, 40, 60, 80, 120, 200, 400] {
        let place = Place::temp(&format!("cut_{millis}"));
        let paths: Vec<PathBuf> = (0..16)
            .map(|n| place.write(&format!("{n}/same.txt"), format!("file {n}").as_bytes()))
            .collect();
        let items: Vec<RecycleItem> = paths.iter().map(|path| item(path)).collect();
        let host = helper().answer_within(Duration::from_millis(millis));
        let mut fs = WinFs::with_shell_host(host);
        let outcome = deleted(&mut fs, &paths, &place.journal(1));
        let found: Vec<_> = items.iter().map(whereabouts).collect();
        for (item, (at_place, ticket)) in items.iter().zip(&found) {
            assert!(
                *at_place != ticket.is_some(),
                "{millis} ms: {} is at its place: {at_place}, in the bin: {ticket:?}",
                item.path.display()
            );
        }
        let in_bin = found.iter().filter(|(_, ticket)| ticket.is_some()).count();
        cut_in_the_middle += usize::from(in_bin > 0 && in_bin < items.len());
        println!("ended after {millis} ms: {in_bin} of 16 were in the bin");
        assert_eq!(outcome.recycled, in_bin, "{millis} ms: {outcome:?}");
        assert!(outcome.uncertain.is_empty(), "{millis} ms: {outcome:?}");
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
        assert!(outcome.completed, "{millis} ms: {outcome:?}");
        assert!(paths.iter().all(|path| !path.exists()));
        let back = undone(&mut disk(), &place.journal(2), &place.journal(3));
        assert!(back.completed, "{millis} ms: {back:?}");
        for (n, path) in paths.iter().enumerate() {
            assert_eq!(std::fs::read(path).unwrap(), format!("file {n}").as_bytes());
        }
    }
    println!("{cut_in_the_middle} runs were cut between two items");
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

/// One at a time: they change the settings of one volume.
static SETTINGS: Mutex<()> = Mutex::new(());

/// The bin's settings of one volume, as they were when this was made.
struct Settings {
    key: String,
    before: [(&'static str, Option<u32>); 2],
}

impl Settings {
    fn of(folder: &Path) -> Settings {
        let drive = folder.to_str().expect("text").get(..3).expect("a drive");
        let output = Command::new("mountvol")
            .args([drive, "/L"])
            .output()
            .expect("mountvol runs");
        let name = String::from_utf8_lossy(&output.stdout).into_owned();
        let guid = name
            .find('{')
            .zip(name.find('}'))
            .map(|(from, to)| name[from..=to].to_string())
            .unwrap_or_else(|| panic!("{drive} has no volume name: {name}"));
        let mut settings = Settings {
            key: format!(
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"
            ),
            before: [("NukeOnDelete", None), ("MaxCapacity", None)],
        };
        settings.before = settings.before.map(|(name, _)| (name, settings.get(name)));
        settings
    }

    fn get(&self, name: &str) -> Option<u32> {
        let output = Command::new("reg")
            .args(["query", &self.key, "/v", name])
            .output()
            .expect("reg runs");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let (_, number) = text.rsplit_once("0x")?;
        u32::from_str_radix(number.trim(), 16).ok()
    }

    fn set(&self, name: &str, value: Option<u32>) {
        let number = value.unwrap_or(0).to_string();
        let done = match value {
            Some(_) => Command::new("reg")
                .args(["add", &self.key, "/v", name, "/t", "REG_DWORD", "/d"])
                .args([&number, "/f"])
                .output(),
            None if self.get(name).is_none() => return,
            None => Command::new("reg")
                .args(["delete", &self.key, "/v", name, "/f"])
                .output(),
        };
        let done = done.expect("reg runs");
        assert!(done.status.success(), "{name}: {done:?}");
        assert_eq!(self.get(name), value);
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        for (name, value) in self.before {
            self.set(name, value);
        }
    }
}

/// The volume to change, if there is one that may be.
fn spare_volume(what: &str) -> Option<PathBuf> {
    let named = std::env::var_os("MDFILE_TEST_SECOND_VOLUME").map(PathBuf::from);
    if named.is_none() {
        eprintln!("skipping {what}: MDFILE_TEST_SECOND_VOLUME names no volume");
    }
    named
}

/// Hand items to Windows with none of the engine's checks before it, as if every estimate
/// had been wrong. Only the helper's guard is left. Each item has to be at its place or in
/// the bin afterwards; what is in the bin is taken out again.
fn send_unchecked(place: &Place, paths: &[PathBuf], what: &str) {
    let items: Vec<RecycleItem> = paths.iter().map(|path| item(path)).collect();
    let mut fs = disk();
    let results = fs.recycle(&items).expect("Windows answers");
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
    let Some(volume) = spare_volume("a bin that is off") else {
        return;
    };
    let _one = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
    let settings = Settings::of(&volume);
    let place = Place::new(&volume, "off");
    let file = place.write("f.txt", b"stays");
    place.write("folder/f.txt", b"stays");
    let items = [file, place.path.join("folder")];
    settings.set("NukeOnDelete", Some(1));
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
    let Some(volume) = spare_volume("a bin that is too small") else {
        return;
    };
    let _one = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
    let settings = Settings::of(&volume);
    let place = Place::new(&volume, "small");
    settings.set("NukeOnDelete", Some(0));
    settings.set("MaxCapacity", Some(2));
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

    // Sent all the same, the last one makes Windows choose. Both of the others are this
    // test's own, so whatever it does to them is only reported.
    let mut fs = disk();
    let items: Vec<RecycleItem> = parts.iter().map(|path| item(path)).collect();
    let mut last = Vec::new();
    for item in &items {
        last = fs.recycle(std::slice::from_ref(item)).expect("an answer");
    }
    let found: Vec<_> = items.iter().map(whereabouts).collect();
    println!("a full bin: {last:?}");
    for (item, (at_place, ticket)) in items.iter().zip(&found) {
        println!(
            "a full bin: {} is at its place: {at_place}, in the bin: {}",
            item.path.display(),
            ticket.is_some()
        );
    }
    assert!(
        found[2].0 != found[2].1.is_some(),
        "the one just sent is safe"
    );
    for ticket in found.into_iter().filter_map(|(_, ticket)| ticket) {
        place.take_out(&ticket);
    }
}

/// The second volume, mounted in a folder of its own for a while.
struct Mounted(PathBuf);

impl Mounted {
    fn new(volume: &Path) -> Option<Mounted> {
        let drive = volume.to_str().expect("text").get(..3).expect("a drive");
        let name = Command::new("mountvol").args([drive, "/L"]).output();
        let name = String::from_utf8_lossy(&name.expect("mountvol runs").stdout).into_owned();
        let folder = std::env::temp_dir().join(format!("mdfile_mounted_{}", std::process::id()));
        std::fs::create_dir(&folder).expect("an empty folder");
        let folder = WinFs::new().final_path(&folder).expect("its real path");
        let done = Command::new("mountvol")
            .arg(&folder)
            .arg(name.trim())
            .output()
            .expect("mountvol runs");
        if !done.status.success() {
            // It takes an administrator.
            eprintln!("skipping a volume in a folder: {done:?}");
            let _ = std::fs::remove_dir(&folder);
            return None;
        }
        Some(Mounted(folder))
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("mountvol").arg(&self.0).arg("/D").output();
        // Only an empty folder goes this way, and none that still leads to the volume.
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// A volume that has no letter where the item is has its bin all the same.
#[test]
fn a_volume_mounted_in_a_folder_has_a_bin() {
    let Some(volume) = spare_volume("a volume in a folder") else {
        return;
    };
    let _one = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
    let place = Place::new(&volume, "mounted");
    let direct = place.write("f.txt", b"by the letter");
    let Some(mounted) = Mounted::new(&volume) else {
        return;
    };
    let mut path = mounted.0.clone();
    path.extend(direct.components().skip(2));
    assert_eq!(item(&path).identity, item(&direct).identity);
    let mut fs = disk();
    let by_folder = fs.bin_room(&path).expect("the bin answers");
    assert_eq!(by_folder, fs.bin_room(&direct).expect("the bin answers"));
    assert!(matches!(by_folder.state, BinState::Open { .. }));

    // What Windows makes of the path is not known: it has to end in one place or the other.
    let sent = item(&path);
    let outcome = deleted(&mut fs, std::slice::from_ref(&path), &place.journal(1));
    let (at_place, ticket) = whereabouts(&sent);
    println!("a volume in a folder: at its place: {at_place}, in the bin: {ticket:?}, {outcome:?}");
    assert!(at_place != ticket.is_some());
    if let Some(ticket) = ticket {
        fs.restore(&ticket, &path).expect("back again");
        let _ = fs.clear_record(&ticket);
    }
    assert_eq!(std::fs::read(&direct).unwrap(), b"by the letter");
}

#[test]
fn a_volume_whose_bin_was_never_set_up_works() {
    let Some(volume) = spare_volume("a bin without settings") else {
        return;
    };
    let _one = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
    let settings = Settings::of(&volume);
    settings.set("NukeOnDelete", None);
    settings.set("MaxCapacity", None);
    let place = Place::new(&volume, "unset");
    let file = place.write("f.txt", b"on the other volume");
    send_unchecked(&place, std::slice::from_ref(&file), "no settings");
    let file = place.write("f.txt", b"once more");
    let outcome = deleted(&mut disk(), std::slice::from_ref(&file), &place.journal(1));
    assert!(outcome.completed, "{outcome:?}");
    let back = undone(&mut disk(), &place.journal(1), &place.journal(2));
    assert!(back.completed, "{back:?}");
    assert_eq!(std::fs::read(&file).unwrap(), b"once more");
}
