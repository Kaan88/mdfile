#![windows_subsystem = "windows"]

use s5_service::{
    SERVICE,
    index::{self, ReplayBudget, VolumeIndex},
    installation::{Installation, Roots},
    memory::{LiveMemory, is_limit},
    pipe,
    private_dir::PrivateDir,
    privilege::Token,
    scm::Service,
    win::{self, Handle, invalid},
};
use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::System::EventLog::*;
use windows_sys::Win32::System::Services::*;
use windows_sys::core::PWSTR;

static STOP: AtomicBool = AtomicBool::new(false);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

struct Config {
    owner: String,
    letters: Vec<char>,
    idle: Duration,
    memory: LiveMemory,
    install: Installation,
}

fn configuration() -> io::Result<Config> {
    // Only the installed ImagePath is used. SCM start arguments supplied by clients are ignored.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (owner, letters, idle, memory, data) = match args.as_slice() {
        [owner, letters, idle, data] => (owner, letters, idle, LiveMemory::default(), data),
        [owner, letters, idle, memory, data] => {
            let limit = memory
                .to_str()
                .ok_or_else(|| invalid("invalid live-memory ceiling"))?;
            (owner, letters, idle, LiveMemory::from_mib(limit)?, data)
        }
        _ => return Err(invalid("invalid service configuration")),
    };
    let owner = owner
        .to_str()
        .filter(|sid| pipe::valid_sid(sid))
        .ok_or_else(|| invalid("invalid owner SID"))?
        .to_owned();
    let letters = letters
        .to_str()
        .ok_or_else(|| invalid("invalid drive list"))?;
    let mut unique = Vec::new();
    for drive in letters.split(',') {
        let mut chars = drive.chars();
        let drive = chars
            .next()
            .filter(char::is_ascii_uppercase)
            .ok_or_else(|| invalid("invalid drive letter"))?;
        if chars.next().is_some() || unique.contains(&drive) {
            return Err(invalid("invalid or duplicate drive letter"));
        }
        unique.push(drive);
    }
    let idle = idle
        .to_str()
        .and_then(|text| text.parse().ok())
        .filter(|n| (5..=3600).contains(n))
        .ok_or_else(|| invalid("idle timeout must be 5-3600 seconds"))?;
    let install = Roots::system()?.from_paths(&std::env::current_exe()?, Path::new(data))?;
    Ok(Config {
        owner,
        letters: unique,
        idle: Duration::from_secs(idle),
        memory,
        install,
    })
}

fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

unsafe extern "system" fn control(
    code: u32,
    _: u32,
    _: *mut core::ffi::c_void,
    _: *mut core::ffi::c_void,
) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.store(true, Ordering::Relaxed);
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

fn report(handle: SERVICE_STATUS_HANDLE, state: u32, code: u32) -> io::Result<()> {
    let pending = matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: u32::from(pending),
        dwWaitHint: if pending { 30_000 } else { 0 },
    };
    // SAFETY: controller handle from RegisterServiceCtrlHandlerExW and a live status structure.
    win::check(unsafe { SetServiceStatus(handle, &status) })
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    // SAFETY: NUL-terminated service name and a static callback. Start arguments are ignored.
    let status = unsafe {
        RegisterServiceCtrlHandlerExW(win::wide(SERVICE).as_ptr(), Some(control), null_mut())
    };
    if status.is_null() {
        return;
    }
    let result = (|| {
        report(status, SERVICE_START_PENDING, 0)?;
        let config = configuration()?;
        let data = PrivateDir::open(&config.install.data)
            .map_err(|e| io::Error::other(format!("refusing unverified S5 data directory: {e}")))?;
        let pipe = pipe::server(&config.owner)?;
        report(status, SERVICE_RUNNING, 0)?;
        run(status, &config, &pipe, data)
    })();
    let code = result.err().map_or(0, |e| {
        log_error(&e);
        e.raw_os_error().unwrap_or(13) as u32
    });
    let _ = report(status, SERVICE_STOPPED, code);
}

fn main() -> io::Result<()> {
    let name = win::wide(SERVICE);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_ptr().cast_mut(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: the dispatch table and its string remain live until SCM exits the process.
    win::check(unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) })
}

fn log_error(error: &io::Error) {
    let source = win::wide(SERVICE);
    let message = win::wide(error.to_string());
    // SAFETY: local event source, valid insertion string and no binary data. SCM separately
    // receives a nonzero stopped status if the Application event cannot be recorded.
    unsafe {
        let log = RegisterEventSourceW(null(), source.as_ptr());
        if !log.is_null() {
            ReportEventW(
                log,
                EVENTLOG_ERROR_TYPE,
                0,
                1,
                null_mut(),
                1,
                0,
                &message.as_ptr(),
                null(),
            );
            DeregisterEventSource(log);
        }
    }
}

fn run(
    status: SERVICE_STATUS_HANDLE,
    config: &Config,
    server: &Handle,
    data: PrivateDir,
) -> io::Result<()> {
    let mut indexes = Vec::<VolumeIndex>::new();
    let mut unavailable = Vec::new();
    // A status-only session reads the live token without building or saving an index.
    let mut index_started = false;
    let mut index_ready_memory = None;
    let mut last_query = Instant::now();
    let mut last_catch_up = last_query;
    while !stopping() && last_query.elapsed() < config.idle {
        if !pipe::accept(server)? {
            if last_catch_up.elapsed() >= Duration::from_secs(1) {
                let mut budget = ReplayBudget::for_request();
                for volume in &mut indexes {
                    if let Err(error) = volume.refresh(&mut budget, &stopping) {
                        log_error(&error);
                    }
                }
                last_catch_up = Instant::now();
            }
            sleep(Duration::from_millis(10));
            continue;
        }
        let mut exit_after_reply = false;
        let mut request = [0; pipe::REQUEST];
        if let Ok(len) = pipe::read(server, &mut request, REQUEST_TIMEOUT) {
            let response = match std::str::from_utf8(&request[..len]) {
                Ok("UNINSTALL") => match pipe::is_installer(server, &config.owner) {
                    Ok(true) => match Service::open(DELETE | SERVICE_CHANGE_CONFIG).and_then(|service| {
                        service.disable()?;
                        Ok(service)
                    }) {
                        Ok(service) => return finish_uninstall(status, server, service, data, &config.install),
                        Err(e) => Err(e),
                    },
                    Ok(false) => Err(io::ErrorKind::PermissionDenied.into()),
                    Err(e) => Err(e),
                },
                Ok("SIMULATE-EXPIRED") => match pipe::is_installer(server, &config.owner) {
                    Ok(true) if !indexes.is_empty() => indexes.iter_mut().try_for_each(|v| v.save_expired_cursor(&data)).map(|()| {
                        exit_after_reply = true;
                        "OK saved a deliberately expired cursor and stopped; next start must rebuild\n".to_owned()
                    }),
                    Ok(true) => Err(invalid("no volumes available for expiry test")),
                    Ok(false) => Err(io::ErrorKind::PermissionDenied.into()),
                    Err(e) => Err(e),
                },
                Ok(command) => {
                    let mut budget = ReplayBudget::for_request();
                    if !index_started && (command == "ENUM" || command.starts_with("FIND ")) {
                        index_started = true;
                        for &letter in &config.letters {
                            if stopping() { break; }
                            match VolumeIndex::start(letter, &data, &mut budget, config.memory, log_error, stopping) {
                                Ok(volume) => indexes.push(volume),
                                Err(error) => {
                                    log_error(&error);
                                    unavailable.push(format!("{letter}: {error}"));
                                }
                            }
                        }
                        index_ready_memory = win::memory_usage().ok();
                    }
                    request_command(command, &mut indexes, &unavailable, config.memory, index_ready_memory)
                },
                Err(_) => Err(invalid("request must be UTF-8")),
            };
            let response = response.unwrap_or_else(|e| format!("ERR {e}\n"));
            reply(server, &response);
            last_query = Instant::now();
        }
        pipe::disconnect(server);
        if exit_after_reply {
            return Ok(());
        }
    }
    report(status, SERVICE_STOP_PENDING, 0)?;
    let mut budget = ReplayBudget::for_request();
    for volume in &mut indexes {
        // The previously validated cursor remains a valid restart point even if a late refresh
        // is interrupted. Idle exit refreshes to shorten the next service start.
        if !stopping()
            && let Err(error) = volume.refresh(&mut budget, &stopping)
        {
            if !is_limit(&error) {
                return Err(error);
            }
            log_error(&error);
        }
        if let Err(error) = volume.save(&data) {
            if !is_limit(&error) {
                return Err(error);
            }
            log_error(&error);
        }
    }
    Ok(())
}

fn reply(server: &Handle, response: &str) {
    if pipe::write(server, response.as_bytes(), REQUEST_TIMEOUT).is_ok() {
        // Acknowledgement ensures DisconnectNamedPipe cannot discard the reply.
        let _ = pipe::read(server, &mut [0; 1], REQUEST_TIMEOUT);
    }
}

fn request_command(
    command: &str,
    volumes: &mut [VolumeIndex],
    unavailable: &[String],
    memory: LiveMemory,
    index_ready: Option<win::MemoryUsage>,
) -> io::Result<String> {
    let first_sample = index_ready.map_or_else(String::new, |sample| {
        format!(
            " index_ready_private_bytes={} index_ready_peak_pagefile_bytes={}",
            sample.private_bytes, sample.peak_pagefile_bytes
        )
    });
    if command == "STATUS" {
        let usage = win::memory_usage()?;
        let mut response = format!(
            "OK private_bytes={} peak_pagefile_bytes={} memory_limit_bytes={}{first_sample}\n",
            usage.private_bytes,
            usage.peak_pagefile_bytes,
            memory.bytes()
        );
        for v in volumes {
            let quarantined = v.quarantined_count();
            let lag = v.cursor_lag();
            writeln!(response, "{} mode={} startup_ms={} startup_replayed={} files={} names={} journal={:#x} cursor={} head={} history_gap={} saved_bytes={} saved_names={} catching_up={} cursor_lag_bytes={lag} quarantined={quarantined} replay_batches={} replay_read_ms={:.2} replay_ms={:.2}",
                v.volume.root, v.startup, v.startup_ms, v.startup_replayed, v.files.len() - quarantined, v.name_count(),
                v.journal_id, v.cursor, v.journal_head(), v.history_gap(), v.snapshot_bytes, v.snapshot_names, if v.catching_up() { "yes" } else { "no" },
                v.replay_stats.batches, v.replay_stats.read.as_secs_f64() * 1000.0, v.replay_stats.total.as_secs_f64() * 1000.0).unwrap();
            if let Some(sample) = v.saved_memory {
                writeln!(
                    response,
                    "{} saved_private_bytes={} saved_peak_pagefile_bytes={}",
                    v.volume.root, sample.private_bytes, sample.peak_pagefile_bytes
                )
                .unwrap();
            }
        }
        for error in unavailable {
            writeln!(response, "unavailable {error}").unwrap();
        }
        for (name, enabled) in Token::current()?.state()? {
            writeln!(
                response,
                "privilege={name} present=yes enabled={}",
                if enabled { "yes" } else { "no" }
            )
            .unwrap();
        }
        return Ok(response);
    }
    if volumes.is_empty() {
        return Err(invalid(&format!(
            "no volumes available: {}",
            unavailable.join(", ")
        )));
    }
    if command == "ENUM" {
        if !unavailable.is_empty() {
            return Err(invalid(&format!(
                "configured volumes unavailable: {}",
                unavailable.join(", ")
            )));
        }
        let mut response = String::from("OK\n");
        for v in volumes {
            let (next, rows) = v.enumerate_sample().map_err(|e| {
                io::Error::other(format!("{} FSCTL_ENUM_USN_DATA: {e}", v.volume.root))
            })?;
            if rows.is_empty() {
                return Err(invalid("FSCTL_ENUM_USN_DATA returned zero rows"));
            }
            writeln!(
                response,
                "{} FSCTL_ENUM_USN_DATA rows={} next_frn={next}",
                v.volume.root,
                rows.len()
            )
            .unwrap();
        }
        return Ok(response);
    }
    let needle = command
        .strip_prefix("FIND ")
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| invalid("unknown or empty request"))?;
    let start = Instant::now();
    for v in volumes.iter_mut() {
        v.sample_head()?;
    }
    let lag = volumes.iter().fold(0u64, |total, volume| {
        total.saturating_add(volume.cursor_lag())
    });
    let catching_up = volumes.iter().any(VolumeIndex::catching_up);
    let head = start.elapsed();
    let needle = needle.to_lowercase();
    let mut hits = 0;
    let mut search = Duration::ZERO;
    let mut format = Duration::ZERO;
    let mut rows = String::new();
    for v in volumes {
        let now = Instant::now();
        // Forty bytes is below the minimum serialized row size.
        let (count, matches) = v.find(&needle, (pipe::RESPONSE - rows.len()) / 40);
        search += now.elapsed();
        hits += count;
        let now = Instant::now();
        for (frn, ordinal) in matches {
            if rows.len() >= pipe::RESPONSE - 8192 {
                break;
            }
            let link = &v.files[&frn][ordinal];
            writeln!(
                rows,
                "{}\t{frn:016x}\t{:016x}\t{}\t{}",
                v.volume.root,
                link.parent,
                link.namespace,
                String::from_utf16_lossy(&link.name).escape_debug()
            )
            .unwrap();
        }
        format += now.elapsed();
    }
    let partial = unavailable.len();
    let usage = win::memory_usage()?;
    Ok(format!(
        "OK hits={hits} head_ms={:.2} scan_ms={:.2} format_ms={:.2} row_bytes={} unavailable_volumes={partial} catching_up={} cursor_lag_bytes={lag} private_bytes={} peak_pagefile_bytes={}{first_sample}\n{rows}",
        head.as_secs_f64() * 1000.0,
        search.as_secs_f64() * 1000.0,
        format.as_secs_f64() * 1000.0,
        rows.len(),
        if catching_up { "yes" } else { "no" },
        usage.private_bytes,
        usage.peak_pagefile_bytes,
    ))
}

fn finish_uninstall(
    status: SERVICE_STATUS_HANDLE,
    server: &Handle,
    service: Service,
    data: PrivateDir,
    install: &Installation,
) -> io::Result<()> {
    // Already disabled. This branch always exits without serving another query or saving,
    // even if deregistration or cleanup fails. The pipe is used only for the final reply.
    let marked = service.delete();
    drop(service);
    let reported = report(status, SERVICE_STOP_PENDING, 0);
    let result = (|| {
        marked?;
        reported?;
        let binary = PrivateDir::open(&install.bin)?;
        index::remove_data(data)?;
        binary.defer_image_removal()
    })();
    let response = match &result {
        Ok(()) => format!(
            "OK installation={} removed service and data; protected executable and binary directory queued for deletion at reboot\n",
            install.name
        ),
        Err(e) => format!("ERR service is stopping without saving; uninstall incomplete: {e}\n"),
    };
    reply(server, &response);
    pipe::disconnect(server);
    result
}
