//! For the tests that change the Recycle Bin's settings or take a drive letter away: the
//! volume that CI makes for them (`.github/ci/test-volumes.ps1`), and nothing else.
//!
//! `MDFILE_TEST_SECOND_VOLUME` alone does not say that a volume is there for that: on
//! somebody's own PC it may name a real drive, and a test run that is killed in the middle
//! would leave that drive with its bin off. So the volume has to carry the label that the
//! script gives it, and its bin has to be empty. Otherwise the test fails and touches
//! nothing.
//!
//! `crates/mdfile/tests/recycle.rs` uses this file too, so it needs only `std`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const LABEL: &str = "MDTEST";

/// One test at a time.
static TAKEN: Mutex<()> = Mutex::new(());

/// The volume, for as long as this lives. Its bin's settings are put back at the end.
pub struct SpareVolume {
    /// A folder on it.
    pub folder: PathBuf,
    /// `T:`
    drive: String,
    /// `\\?\Volume{…}\`
    name: String,
    before: [(&'static str, Option<u32>); 2],
    _one: MutexGuard<'static, ()>,
}

fn output(program: &str, arguments: &[&str]) -> String {
    let output = Command::new(program)
        .args(arguments)
        .output()
        .unwrap_or_else(|error| panic!("{program}: {error}"));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

impl SpareVolume {
    /// `None`, with a line that says so, when there is no second volume at all.
    pub fn take(what: &str) -> Option<SpareVolume> {
        let Some(folder) = std::env::var_os("MDFILE_TEST_SECOND_VOLUME").map(PathBuf::from) else {
            eprintln!("skipping {what}: MDFILE_TEST_SECOND_VOLUME names no volume");
            return None;
        };
        let one = TAKEN.lock().unwrap_or_else(|error| error.into_inner());
        let drive = folder
            .to_str()
            .and_then(|path| path.get(..2))
            .filter(|drive| drive.ends_with(':'))
            .expect("a folder on a drive with a letter")
            .to_string();
        let label = output("cmd", &["/C", "vol", &drive]);
        assert!(
            label.split_whitespace().any(|word| word == LABEL),
            "{drive} is not labelled {LABEL}, so it is not a volume to try things on: {label}"
        );
        assert_eq!(
            in_the_bin(&drive),
            Vec::<PathBuf>::new(),
            "its bin is in use"
        );
        let name = output("mountvol", &[&format!("{drive}\\"), "/L"]);
        let name = name.trim().to_string();
        assert!(
            name.starts_with(r"\\?\Volume{"),
            "{drive} has no name: {name}"
        );
        let mut volume = SpareVolume {
            folder,
            drive,
            name,
            before: [("NukeOnDelete", None), ("MaxCapacity", None)],
            _one: one,
        };
        volume.before = volume.before.map(|(name, _)| (name, volume.setting(name)));
        Some(volume)
    }

    fn key(&self) -> String {
        let guid = &self.name[self.name.find('{').expect("a name")..=self.name.len() - 2];
        format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}")
    }

    fn setting(&self, name: &str) -> Option<u32> {
        let text = output("reg", &["query", &self.key(), "/v", name]);
        let (_, number) = text.rsplit_once("0x")?;
        u32::from_str_radix(number.trim(), 16).ok()
    }

    /// Change one of the bin's settings: `NukeOnDelete`, or `MaxCapacity` in megabytes.
    pub fn set(&self, name: &str, value: Option<u32>) {
        assert!(self.try_set(name, value), "{name} does not stay {value:?}");
    }

    /// Windows writes these settings itself when it first needs them, and Explorer may be
    /// about to after the last test. So the change has to hold for a moment.
    fn try_set(&self, name: &str, value: Option<u32>) -> bool {
        let (key, number) = (self.key(), value.unwrap_or(0).to_string());
        for _ in 0..20 {
            if self.setting(name) != value {
                match value {
                    Some(_) => output(
                        "reg",
                        &[
                            "add",
                            &key,
                            "/v",
                            name,
                            "/t",
                            "REG_DWORD",
                            "/d",
                            &number,
                            "/f",
                        ],
                    ),
                    None => output("reg", &["delete", &key, "/v", name, "/f"]),
                };
            }
            std::thread::sleep(Duration::from_millis(250));
            if self.setting(name) == value {
                return true;
            }
        }
        false
    }

    /// Show the volume in a folder of its own and nowhere else: its letter is gone until
    /// this is dropped. `None` when that takes rights this process does not have.
    #[allow(dead_code)] // only one of the two that use this file does that
    pub fn in_a_folder(&self) -> Option<InAFolder<'_>> {
        let folder = std::env::temp_dir().join(format!("mdfile_mounted_{}", std::process::id()));
        std::fs::create_dir(&folder).expect("an empty folder");
        let text = folder.to_str().expect("text");
        output("mountvol", &[text, &self.name]);
        let mounted = InAFolder {
            volume: self,
            folder,
        };
        let work = mounted
            .folder
            .join(self.folder.file_name().expect("a folder"));
        if !work.is_dir() {
            eprintln!("skipping a volume in a folder: it takes an administrator");
            return None;
        }
        output("mountvol", &[&format!("{}\\", self.drive), "/D"]);
        assert!(!self.folder.exists(), "{} has its letter still", self.drive);
        Some(mounted)
    }
}

impl Drop for SpareVolume {
    fn drop(&mut self) {
        let back = self
            .before
            .map(|(name, value)| self.try_set(name, value))
            .iter()
            .all(|done| *done);
        assert!(
            back || std::thread::panicking(),
            "the bin's settings are not what they were"
        );
    }
}

#[allow(dead_code)]
pub struct InAFolder<'a> {
    volume: &'a SpareVolume,
    folder: PathBuf,
}

#[allow(dead_code)]
impl InAFolder<'_> {
    /// The volume's own folder, by its other path.
    pub fn work(&self) -> PathBuf {
        let name = self.volume.folder.file_name().expect("a folder");
        self.folder.join(name)
    }
}

impl Drop for InAFolder<'_> {
    fn drop(&mut self) {
        let drive = format!("{}\\", self.volume.drive);
        output("mountvol", &[&drive, &self.volume.name]);
        output("mountvol", &[self.folder.to_str().expect("text"), "/D"]);
        // Only an empty folder goes this way, and none that still leads to the volume.
        let _ = std::fs::remove_dir(&self.folder);
        assert!(
            self.volume.folder.exists() || std::thread::panicking(),
            "{drive} did not come back"
        );
    }
}

/// Every item in every account's bin on the drive.
fn in_the_bin(drive: &str) -> Vec<PathBuf> {
    let entries = |folder: &Path| {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>()
    };
    entries(Path::new(&format!("{drive}\\$Recycle.Bin")))
        .iter()
        .flat_map(|account| entries(account))
        .filter(|item| {
            item.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("$R"))
        })
        .collect()
}
