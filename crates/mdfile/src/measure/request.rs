//! Validate before any settings access. Fixture I/O waits for first presentation.
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Disabled,
    Empty,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub id: String,
    pub mode: String,
    pub state: State,
    pub expected: usize,
    pub fixture: String,
    campaign: String,
    boot: String,
    index: usize,
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s != "00000000-0000-0000-0000-000000000000"
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
        })
}

fn local(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && &b[1..3] == b":\\"
        && s[3..].split('\\').all(|part| {
            !part.is_empty()
                && !part.ends_with([' ', '.'])
                && !part.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
                && !part.chars().any(char::is_control)
        })
}

fn invalid() -> io::Error {
    io::Error::other("invalid or reused M1 run directory")
}

impl Request {
    pub fn decode(args: &[OsString], json: &str) -> Result<Self, String> {
        let r: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let slot = match (r.mode.as_str(), r.expected) {
            ("warm", 1000 | 100000) => r.index <= 30,
            ("after-reboot", 1000 | 100000) => (1..=5).contains(&r.index),
            ("scroll", 100000) => r.index <= 5,
            #[cfg(debug_assertions)]
            ("smoke", 64) => r.index == 0,
            _ => false,
        };
        if args.len() != 3
            || args[0] != "--measure-m1"
            || args[1] != "--"
            || args[2].to_str() != Some(&r.fixture)
            || !local(&r.fixture)
            || !slot
            || ![&r.id, &r.campaign, &r.boot].into_iter().all(|s| uuid(s))
        {
            return Err("invalid M1 measurement request".into());
        }
        Ok(r)
    }

    pub fn directory(&self) -> io::Result<PathBuf> {
        let dir = env::current_dir()?;
        let slot = match (self.mode.as_str(), self.index) {
            ("after-reboot", _) => format!("run-{}", self.boot),
            (_, 0) => "warmup".into(),
            (_, i) => format!("run-{i:02}"),
        };
        let series = dir.parent().ok_or_else(invalid)?;
        let root = series.parent().ok_or_else(invalid)?;
        let profile = dir.join("profile");
        let prefix = if self.state == State::Empty {
            "empty-"
        } else {
            ""
        };
        if !dir.to_str().is_some_and(local)
            || dir.file_name() != Some(slot.as_ref())
            || series.file_name()
                != Some(format!("{prefix}{}-{}", self.mode, self.expected).as_ref())
            || ["APPDATA", "LOCALAPPDATA", "USERPROFILE"]
                .iter()
                .any(|key| env::var_os(key).as_deref() != Some(profile.as_os_str()))
        {
            return Err(invalid());
        }
        plain(&dir)?;
        let mut names = Vec::new();
        for item in fs::read_dir(&dir)? {
            let item = item?;
            check_component(&item.path())?;
            names.push(item.file_name());
        }
        names.sort();
        if names != ["log.txt", "profile", "request.json"]
            || fs::read_dir(profile)?.next().is_some()
            || serde_json::from_slice::<Self>(&fs::read(dir.join("request.json"))?)? != *self
        {
            return Err(invalid());
        }
        let manifest = root.join("campaign.json");
        check_component(&manifest)?;
        let m: serde_json::Value = serde_json::from_slice(&fs::read(manifest)?)?;
        let campaign = if self.state == State::Empty {
            if m["comparison"]["campaign"] == m["campaign"] {
                return Err(invalid());
            }
            &m["comparison"]
        } else {
            &m
        };
        if m["state"] != "disabled"
            || campaign["campaign"] != self.campaign
            || campaign["state"] != serde_json::to_value(self.state)?
            || m["out"].as_str() != root.to_str()
            || m["fixtures"][self.expected.to_string()] != self.fixture
        {
            return Err(invalid());
        }
        let reservation = root.join(format!("boot-{}.json", self.boot));
        check_component(&reservation)?;
        let marker: serde_json::Value = serde_json::from_slice(&fs::read(reservation)?)?;
        let mut expected = serde_json::json!({"campaign": m["campaign"], "boot": self.boot});
        if self.mode == "after-reboot" {
            if m["prepared_boot"]
                .as_str()
                .is_none_or(|b| !uuid(b) || b == self.boot)
            {
                return Err(invalid());
            }
            expected["state"] = "pending".into();
            expected["cold"] = serde_json::to_value(self)?;
        }
        if marker != expected {
            return Err(invalid());
        }
        Ok(dir)
    }

    pub fn check_fixture(&self, dir: &Path) -> io::Result<()> {
        let root = dir.ancestors().nth(2).ok_or_else(invalid)?;
        // The runner checks the fixed volume mapping on this boot. Reject
        // redirected components before entering the production listing path.
        let fixture = Path::new(&self.fixture);
        plain(fixture)?;
        if !fixture.is_dir()
            || fixture.starts_with(root)
            || root.starts_with(fixture)
            || crate::navigation::start_folder(fixture).is_none_or(|p| p.to_path_buf() != fixture)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn plain(path: &Path) -> io::Result<()> {
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        check_component(part)?;
    }
    Ok(())
}

fn check_component(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    #[cfg(not(windows))]
    if meta.is_symlink() {
        return Err(invalid());
    }
    Ok(())
}
