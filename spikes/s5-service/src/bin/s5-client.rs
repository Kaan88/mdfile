use s5_service::{
    installation::{Roots, s5_name},
    pending, pipe,
    private_dir::IMAGE,
    scm::Service,
    win::{Handle, check, invalid},
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Component, Path, Prefix};
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_PIPE_BUSY,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FindClose, FindFirstFileW, WIN32_FIND_DATAW, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken};

#[path = "s5-client/fixture.rs"]
mod fixture;
use fixture::Fixture;

const START_TIMEOUT: Duration = Duration::from_secs(240);
const POLL: Duration = Duration::from_millis(20);

fn client() -> io::Result<Service> {
    Service::open(SERVICE_QUERY_STATUS | SERVICE_START)
}

fn connect(service: &Service) -> io::Result<Handle> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        let status = service.status()?;
        if status.dwCurrentState == SERVICE_STOPPED {
            return Err(io::Error::other(format!(
                "service stopped, Win32 exit {}",
                status.dwWin32ExitCode
            )));
        }
        if status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0 {
            match pipe::open_client() {
                Ok(handle) => {
                    pipe::check_peer(&handle, status.dwProcessId)?;
                    return Ok(handle);
                }
                Err(e)
                    if matches!(
                        e.raw_os_error().map(|n| n as u32),
                        Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                    ) =>
                {
                    ()
                }
                Err(e) => return Err(e),
            }
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        sleep(POLL);
    }
}

fn send(service: &Service, command: &str) -> io::Result<String> {
    if command.len() > pipe::REQUEST {
        return Err(invalid("command exceeds pipe request limit"));
    }
    let pipe = connect(service)?;
    pipe::write(&pipe, command.as_bytes(), START_TIMEOUT)?;
    let mut buf = vec![0; pipe::RESPONSE];
    let n = pipe::read(&pipe, &mut buf, START_TIMEOUT)?;
    pipe::write(&pipe, b"+", Duration::from_secs(2))?;
    let answer = std::str::from_utf8(&buf[..n]).map_err(|_| invalid("invalid reply encoding"))?;
    if !answer.starts_with("OK") {
        return Err(io::Error::other(answer.trim().to_owned()));
    }
    Ok(answer.to_owned())
}

fn bench(service: &Service, needle: &str) -> io::Result<String> {
    let before = service.status()?.dwCurrentState;
    let start = Instant::now();
    service.start()?;
    let request = format!("FIND {needle}");
    let first = send(service, &request)?;
    println!(
        "SCM initial state {before}; StartService through first reply {:.2} ms; response_bytes={}; {}",
        start.elapsed().as_secs_f64() * 1000.0,
        first.len(),
        first.lines().next().unwrap_or_default()
    );
    let mut times = Vec::new();
    for query in 1..=5 {
        let start = Instant::now();
        let answer = send(service, &request)
            .map_err(|e| io::Error::new(e.kind(), format!("later query {query}: {e}")))?;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        times.push(ms);
        println!(
            "later query {query}: {ms:.2} ms; response_bytes={}; {}",
            answer.len(),
            answer.lines().next().unwrap_or_default()
        );
    }
    times.sort_by(f64::total_cmp);
    println!(
        "later queries median {:.2} ms (five, {:.2}–{:.2} ms)",
        times[2], times[0], times[4]
    );
    Ok(first)
}

fn caught_up(service: &Service, drive: &str, needle: &str, reply: String) -> io::Result<String> {
    if !reply.lines().next().is_some_and(|line| {
        line.split_whitespace()
            .any(|field| field == "catching_up=yes")
    }) {
        return Ok(reply);
    }
    let status = send(service, "STATUS")?;
    let (mut journal, _, mut target, _) = journal_position(&status, drive)?;
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        // Wait for the head sampled after the fixture changes. A busy volume can keep
        // advancing forever, so a zero lag at the time of comparison is unnecessary.
        sleep(Duration::from_millis(100));
        let status = send(service, "STATUS")?;
        let (current, cursor, head, gap) = journal_position(&status, drive)?;
        if journal != current {
            (journal, target) = (current, head);
        }
        if !gap && cursor >= target {
            return send(service, &format!("FIND {needle}"));
        }
    }
    Err(invalid(
        "journal replay did not reach the fixture's sampled cursor",
    ))
}

fn journal_position(status: &str, drive: &str) -> io::Result<(u64, i64, i64, bool)> {
    let row = status
        .lines()
        .find(|line| line.split_whitespace().next() == Some(drive))
        .ok_or_else(|| invalid("missing fixture journal status"))?;
    let field = |prefix| {
        row.split_whitespace()
            .find_map(|word| word.strip_prefix(prefix))
            .ok_or_else(|| invalid("missing fixture journal position"))
    };
    Ok((
        u64::from_str_radix(field("journal=")?.trim_start_matches("0x"), 16)
            .map_err(io::Error::other)?,
        field("cursor=")?.parse().map_err(io::Error::other)?,
        field("head=")?.parse().map_err(io::Error::other)?,
        field("history_gap=")?.parse().map_err(io::Error::other)?,
    ))
}

fn wait_idle(service: &Service) -> io::Result<()> {
    println!("waiting for SCM idle exit");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3660) {
        let status = service.status()?;
        if status.dwCurrentState == SERVICE_STOPPED {
            if status.dwWin32ExitCode != 0 {
                return Err(io::Error::from_raw_os_error(status.dwWin32ExitCode as i32));
            }
            if status.dwProcessId != 0 {
                return Err(invalid("stopped service still has a PID"));
            }
            println!(
                "SCM stopped, PID 0 after {:.1} s without queries",
                start.elapsed().as_secs_f64()
            );
            return Ok(());
        }
        sleep(Duration::from_millis(250));
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn restricted(service: &Service) -> io::Result<()> {
    send(service, "STATUS")?; // prove the ordinary account can use the pipe first
    let mut process = null_mut();
    // SAFETY: pseudo-handle of this process and output pointer.
    check(unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut process,
        )
    })?;
    let process = Handle::new(process)?;
    let mut sid_storage = [0usize; 16];
    let mut sid_size = std::mem::size_of_val(&sid_storage) as u32;
    let sid = sid_storage.as_mut_ptr().cast();
    // SAFETY: storage is aligned and exceeds SECURITY_MAX_SID_SIZE.
    check(unsafe { CreateWellKnownSid(WinRestrictedCodeSid, null_mut(), sid, &mut sid_size) })?;
    let restrict = SID_AND_ATTRIBUTES {
        Sid: sid,
        Attributes: 0,
    };
    let mut restricted = null_mut();
    // SAFETY: one valid restricting SID; no disable/delete arrays.
    check(unsafe {
        CreateRestrictedToken(
            process.0,
            DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            1,
            &restrict,
            &mut restricted,
        )
    })?;
    let restricted = Handle::new(restricted)?;
    let mut impersonation = null_mut();
    // SAFETY: valid token, output pointer.
    check(unsafe { DuplicateToken(restricted.0, SecurityImpersonation, &mut impersonation) })?;
    let impersonation = Handle::new(impersonation)?;
    // SAFETY: null selects this thread; immediately revert before any subsequent command.
    check(unsafe { SetThreadToken(null(), impersonation.0) })?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = loop {
        match pipe::open_client() {
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                sleep(POLL)
            }
            result => break result,
        }
    };
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    match result {
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            println!("restricted token denied pipe access (Win32 5)")
        }
        Err(e) => return Err(e),
        Ok(_) => return Err(invalid("restricted token unexpectedly opened the pipe")),
    }
    send(service, "STATUS")?;
    Ok(())
}

fn check_service_access() -> io::Result<()> {
    for (right, access) in [
        ("stop", SERVICE_STOP),
        ("change config", SERVICE_CHANGE_CONFIG),
        ("DELETE", DELETE),
        ("WRITE_DAC", WRITE_DAC),
        ("WRITE_OWNER", WRITE_OWNER),
    ] {
        match Service::open(access) {
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                println!("SCM denied {right} access to the unelevated installing account");
            }
            Err(e) => return Err(e),
            Ok(_) => return Err(invalid(&format!("SCM unexpectedly granted {right} access"))),
        }
    }
    Ok(())
}

impl Fixture {
    fn compare(&self, answer: &str) -> io::Result<BTreeMap<String, (String, String)>> {
        let mut actual = BTreeMap::new();
        for row in answer.lines().skip(1) {
            let fields: Vec<_> = row.splitn(5, '\t').collect();
            if let [_, file, parent, namespace, name] = fields.as_slice() {
                if *namespace == "2" {
                    return Err(invalid("index returned a DOS-only alias"));
                }
                if name.starts_with(&format!("{}-", self.prefix)) {
                    if actual
                        .insert(name.to_string(), (file.to_string(), parent.to_string()))
                        .is_some()
                    {
                        return Err(invalid("fixture name occurred more than once in the index"));
                    }
                }
            }
        }
        let mut expected = BTreeSet::new();
        for dir in [&self.root, &self.root.join("other")] {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    expected.insert(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
        if !actual.keys().eq(expected.iter()) {
            return Err(invalid(&format!(
                "index differs from fresh temp-folder walk: expected {} names, got {}",
                expected.len(),
                actual.len()
            )));
        }
        println!("index matches fresh walk ({} fixture names)", actual.len());
        Ok(actual)
    }
}

fn scenario(service: &Service, offline: Duration) -> io::Result<()> {
    check_service_access()?;
    if service.status()?.dwCurrentState != SERVICE_STOPPED {
        return Err(invalid("wait for the service to go idle first"));
    }
    let mut f = Fixture::new()?;
    let prefix = fs::canonicalize(&f.root)?;
    let drive = match prefix.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("{}:\\", char::from(letter).to_ascii_uppercase())
            }
            _ => {
                return Err(invalid(
                    "the resolved fixture volume needs an enrolled drive letter",
                ));
            }
        },
        _ => {
            return Err(invalid(
                "the resolved fixture volume needs an enrolled drive letter",
            ));
        }
    };
    println!("Fixture volume is {drive}. It must be included in the install.");
    let original = f.path("original");
    let renamed = f.path("renamed");
    let removed = f.path("removed");
    f.write(&original, b"S5\n")?;
    f.write(&removed, b"S5\n")?;
    for i in 0..32 {
        f.hard_link(&original, &f.alias(i))?;
    }
    // Let the lazy writer settle before measuring an initial raw-MFT scan.
    sleep(Duration::from_secs(6));
    println!("starting cold query series");
    let first = bench(service, &f.prefix)?;
    check_mode(service, &drive, "raw-mft")?;
    let enumeration = send(service, "ENUM")?;
    print!("{enumeration}");
    check_enum(&enumeration, &drive)?;
    let found = f.compare(&caught_up(service, &drive, &f.prefix, first)?)?;
    let (id, parent) = &found[base(&original)];
    for i in 0..32 {
        let (alias_id, alias_parent) = &found[base(&f.alias(i))];
        if alias_id != id || alias_parent == parent {
            return Err(invalid(
                "hard links must share a file ID and have different parent IDs",
            ));
        }
    }
    println!("raw MFT index returned the original and all 32 hard links under one full file ID");
    restricted(service)?;
    wait_idle(service)?;

    f.rename(&original, &renamed)?;
    f.remove(&removed)?;
    f.remove(&f.alias(0))?;
    f.write(&f.path("created-offline"), b"S5\n")?;
    f.hard_link(&renamed, &f.alias(32))?;
    if !offline.is_zero() {
        println!(
            "leaving the service stopped for {} s before checking replay",
            offline.as_secs()
        );
        sleep(offline);
        if service.status()?.dwCurrentState != SERVICE_STOPPED {
            return Err(invalid("service is running at the end of the offline wait"));
        }
    }
    println!("starting offline replay query series");
    let replayed = bench(service, &f.prefix)?;
    let restarted = check_mode(service, &drive, "snapshot+replay")?;
    let saved = restarted
        .lines()
        .find(|line| {
            line.strip_prefix(&drive)
                .is_some_and(|fields| fields.starts_with(" saved_private_bytes="))
        })
        .ok_or_else(|| invalid("missing post-save memory sample for the restarted volume"))?;
    println!("previous process after snapshot save: {saved}");
    f.compare(&caught_up(service, &drive, &f.prefix, replayed)?)?;

    f.remove(&f.alias(1))?;
    f.rename(&renamed, &f.path("renamed-live"))?;
    println!("starting live replay query");
    let start = Instant::now();
    let live = send(service, &format!("FIND {}", f.prefix))?;
    println!(
        "live replay first reply {:.2} ms; {}",
        start.elapsed().as_secs_f64() * 1000.0,
        live.lines().next().unwrap_or_default()
    );
    f.compare(&caught_up(service, &drive, &f.prefix, live)?)?;
    // The non-destructive expired cursor test uses a real MFT rebuild. Give the raw scan
    // the same chance to see updated disk metadata as at the start of the scenario.
    sleep(Duration::from_secs(6));
    print!("{}", send(service, "SIMULATE-EXPIRED")?);
    wait_idle(service)?;
    println!("starting expired-cursor rebuild query");
    let start = Instant::now();
    service.start()?;
    let rebuilt = send(service, &format!("FIND {}", f.prefix))?;
    println!(
        "expired-cursor first reply {:.2} ms; {}",
        start.elapsed().as_secs_f64() * 1000.0,
        rebuilt.lines().next().unwrap_or_default()
    );
    f.compare(&caught_up(service, &drive, &f.prefix, rebuilt)?)?;
    check_mode(service, &drive, "raw-mft-cursor-invalid")?;
    Ok(())
}

fn check_mode(service: &Service, drive: &str, mode: &str) -> io::Result<String> {
    let status = send(service, "STATUS")?;
    print!("{status}");
    if !status.lines().any(|line| {
        line.starts_with(drive)
            && line
                .split_whitespace()
                .any(|word| word == format!("mode={mode}"))
    }) {
        return Err(invalid(&format!(
            "fixture volume {drive} did not start in {mode} mode"
        )));
    }
    Ok(status)
}

fn check_enum(answer: &str, drive: &str) -> io::Result<()> {
    let prefix = format!("{drive} FSCTL_ENUM_USN_DATA rows=");
    if answer
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .any(|row| {
            row.split_once(" next_frn=").is_some_and(|(count, cursor)| {
                count.parse::<usize>().is_ok_and(|n| n > 0) && cursor.parse::<u64>().is_ok()
            })
        })
    {
        Ok(())
    } else {
        Err(invalid(&format!(
            "no successful non-empty FSCTL_ENUM_USN_DATA batch for {drive}"
        )))
    }
}

fn base(path: &Path) -> &str {
    path.file_name().and_then(|value| value.to_str()).unwrap()
}

fn uninstall() -> io::Result<()> {
    let response = {
        let service = client()?;
        let response = service.start().and_then(|()| send(&service, "UNINSTALL"));
        response.map_err(|error| io::Error::other(format!(
            "pipe removal failed: {error}. The verified launcher’s -Uninstall fallback requires Administrator approval."
        )))?
    };
    print!("{response}");
    let name = response
        .split_whitespace()
        .nth(1)
        .and_then(|field| field.strip_prefix("installation="))
        .filter(|name| s5_name(name))
        .ok_or_else(|| invalid("S5 removal reply did not identify the installation"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match Service::open(SERVICE_QUERY_STATUS) {
            Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => {
                return check_removal(false, Some(name));
            }
            Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_MARKED_FOR_DELETE as i32) => (),
            Err(e) => return Err(e),
            Ok(_) => (),
        }
        sleep(POLL);
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn path_present(path: &Path) -> io::Result<bool> {
    let mut info = WIN32_FIND_DATAW::default();
    // SAFETY: exact path and writable find-data structure. Finding a junction reports the entry itself.
    let handle = unsafe { FindFirstFileW(s5_service::win::wide(path).as_ptr(), &mut info) };
    if handle != INVALID_HANDLE_VALUE {
        unsafe { FindClose(handle) };
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    let code = error.raw_os_error().map(|value| value as u32);
    if matches!(code, Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)) {
        Ok(false)
    } else {
        Err(error)
    }
}

fn check_removal(after_reboot: bool, removed: Option<&str>) -> io::Result<()> {
    match Service::open(SERVICE_QUERY_STATUS) {
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => {
            println!("SCM registration: absent");
        }
        Err(e) => return Err(e),
        Ok(_) => return Err(invalid("S5 still has an SCM registration")),
    }
    let roots = Roots::system()?;
    let entries = pending::read()?;
    let mut names = BTreeSet::new();
    if let Some(name) = removed {
        names.insert(name.to_owned());
    } else {
        // SCM no longer has an ImagePath. Discover only exact S5 names under the two
        // known roots, including queued paths whose directories are already gone.
        for root in [&roots.program_files, &roots.program_data] {
            for child in fs::read_dir(root)? {
                let name = child?.file_name().to_string_lossy().to_ascii_lowercase();
                if s5_name(&name) {
                    names.insert(name);
                }
            }
        }
        for entry in &entries {
            let path = entry.path();
            let directory = if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(IMAGE))
            {
                path.parent().unwrap_or(path)
            } else {
                path
            };
            if let Some(name) = directory
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_ascii_lowercase)
                && s5_name(&name)
            {
                let install = roots.named(&name)?;
                if entry.matches(&install.bin)
                    || entry.matches(&install.bin.join(IMAGE))
                    || entry.matches(&install.data)
                {
                    names.insert(name);
                }
            }
        }
    }
    let mut reboot_entries = 0;
    for name in names {
        let install = roots.named(&name)?;
        let bin_present = path_present(&install.bin)?;
        let data_present = path_present(&install.data)?;
        println!(
            "{}: {}",
            install.data.display(),
            if data_present { "present" } else { "absent" }
        );
        println!(
            "{}: {}",
            install.bin.display(),
            if bin_present { "present" } else { "absent" }
        );
        let image = install.bin.join(IMAGE);
        let mut queued = 0;
        for entry in entries.iter().filter(|entry| {
            entry.matches(&install.bin) || entry.matches(&image) || entry.matches(&install.data)
        }) {
            println!("PendingFileRenameOperations (S5): {entry}");
            queued += 1;
        }
        reboot_entries += queued;
        if data_present {
            return Err(invalid("S5 ProgramData directory still exists"));
        }
        if after_reboot && (bin_present || queued != 0) {
            return Err(invalid(
                "S5 binary directory or S5 reboot entries still present",
            ));
        }
        if (removed.is_some() && !bin_present)
            || (bin_present && !pending::has_ordered_deletions(&entries, &install.bin))
        {
            return Err(invalid(
                "the protected binary directory and its reboot entries do not match successful cleanup",
            ));
        }
    }
    if reboot_entries == 0 {
        println!("S5 directories and pending reboot entries: absent");
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let strings: Vec<_> = args.iter().map(String::as_str).collect();
    if strings == ["uninstall"] {
        return uninstall();
    }
    match strings.as_slice() {
        ["check-removal"] => return check_removal(false, None),
        ["check-removal", "--after-reboot"] => return check_removal(true, None),
        _ => (),
    }
    let service = client()?;
    match strings.as_slice() {
        ["bench", needle] => {
            bench(&service, needle)?;
        }
        ["find", needle] => {
            service.start()?;
            print!("{}", send(&service, &format!("FIND {needle}"))?);
        }
        ["status"] => {
            service.start()?;
            print!("{}", send(&service, "STATUS")?);
        }
        ["enum"] => {
            service.start()?;
            print!("{}", send(&service, "ENUM")?);
        }
        ["restricted"] => {
            service.start()?;
            restricted(&service)?;
        }
        ["scenario"] => scenario(&service, Duration::ZERO)?,
        ["scenario", "--one-day"] => scenario(&service, Duration::from_secs(86_400))?,
        ["wait-idle"] => wait_idle(&service)?,
        _ => {
            return Err(invalid(
                "usage: s5-client bench|find <name>, or status|enum|restricted|scenario|wait-idle|uninstall|check-removal",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_real_enum_batch_on_the_fixture_volume() {
        assert!(check_enum("OK\nC:\\ FSCTL_ENUM_USN_DATA rows=37 next_frn=48\n", "C:\\").is_ok());
        for line in [
            "C:\\ FSCTL_ENUM_USN_DATA error=access denied",
            "D:\\ FSCTL_ENUM_USN_DATA rows=37 next_frn=48",
            "C:\\ FSCTL_ENUM_USN_DATA rows=0 next_frn=0",
        ] {
            assert!(check_enum(line, "C:\\").is_err());
        }
    }
}
