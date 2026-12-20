//! Runs only as a verified, short-lived file in the protected installer staging directory.
use s5_service::{
    index,
    installation::{Installation, Roots, fresh_name},
    memory::LiveMemory,
    pending, pipe,
    private_dir::{IMAGE, PrivateDir},
    scm::Service,
    win::{Volume, invalid},
};
use std::io;
use std::path::Path;
use windows_sys::Win32::Foundation::{
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE,
};
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::System::Services::*;

fn install(
    stage: &PrivateDir,
    install: &Installation,
    sid: &str,
    drives: &str,
    idle: &str,
    memory: &str,
) -> io::Result<()> {
    let ceiling = LiveMemory::from_mib(memory)?;
    if !pipe::valid_sid(sid)
        || idle
            .parse::<u32>()
            .ok()
            .is_none_or(|n| !(5..=3600).contains(&n))
    {
        return Err(invalid("invalid SID or idle timeout"));
    }
    let mut seen = Vec::new();
    for letter in drives.split(',') {
        let mut chars = letter.chars();
        let letter = chars
            .next()
            .filter(char::is_ascii_uppercase)
            .ok_or_else(|| invalid("invalid drive letter"))?;
        if chars.next().is_some() || seen.contains(&letter) {
            return Err(invalid("invalid drive list"));
        }
        Volume::drive(letter)?;
        seen.push(letter);
    }
    check_install(install)?;
    let mut source = stage.read(IMAGE)?;
    let image = install.bin.join(IMAGE);
    // Preserve the default ImagePath shape for installed-service verification.
    let ceiling_arg = if ceiling.bytes() == LiveMemory::default().bytes() {
        String::new()
    } else {
        format!(" {memory}")
    };
    let command = format!(
        "\"{}\" {sid} {drives} {idle}{ceiling_arg} \"{}\"",
        path_text(&image)?,
        path_text(&install.data)?
    );
    let bin = PrivateDir::create(&install.bin)?;
    let data = match PrivateDir::create(&install.data) {
        Ok(data) => data,
        Err(e) => return Err(rollback_error(e, bin.remove_directory())),
    };
    let result = (|| {
        let mut target = bin.create_file(IMAGE)?;
        io::copy(&mut source, &mut target)?;
        target.sync_all()?;
        drop(target);
        Service::register(&command, sid)
    })();
    if let Err(e) = result {
        let clean_data = data.remove_directory();
        let clean_bin = bin.remove(IMAGE).and_then(|()| bin.remove_directory());
        return Err(rollback_error(rollback_error(e, clean_data), clean_bin));
    }
    Ok(())
}

fn check_install(install: &Installation) -> io::Result<()> {
    match Service::open(SERVICE_QUERY_STATUS) {
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => (),
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_MARKED_FOR_DELETE as i32) => {
            return Err(invalid(
                "SCM still marks S5 for deletion; wait for the previous service to stop and its handles to close",
            ));
        }
        Err(e) => return Err(e),
        Ok(_) => return Err(invalid("S5 service already exists")),
    }
    if let Some(entry) = pending::blocking_delete(&pending::read()?, install) {
        return Err(invalid(&format!(
            "a new S5 target or its parent is queued for reboot: {entry}"
        )));
    }
    for path in [&install.bin, &install.data] {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(_) => {
                return Err(invalid(&format!(
                    "new S5 target already exists: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn rollback_error(original: io::Error, result: io::Result<()>) -> io::Error {
    match result {
        Ok(()) => original,
        Err(e) => io::Error::other(format!(
            "{original}; protected installation rollback failed: {e}"
        )),
    }
}

fn removal_target(
    roots: &Roots,
    name: Option<&str>,
    access: u32,
) -> io::Result<Option<(Option<Service>, Installation)>> {
    match Service::open(access | SERVICE_QUERY_CONFIG) {
        Ok(service) => {
            let install = roots.from_command(&service.image_command()?)?;
            if name.is_some_and(|name| name != install.name) {
                return Err(invalid(
                    "the requested name differs from the registered S5 installation",
                ));
            }
            Ok(Some((Some(service), install)))
        }
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => name
            .map(|name| new_installation(roots, name).map(|install| (None, install)))
            .transpose(),
        Err(e) => Err(e),
    }
}

fn uninstall(roots: &Roots, name: Option<&str>) -> io::Result<()> {
    let access = SERVICE_QUERY_STATUS | SERVICE_CHANGE_CONFIG | SERVICE_STOP | DELETE;
    let Some((service, install)) = removal_target(roots, name, access)? else {
        return Err(invalid(
            "SCM has no S5 registration. To finish a partial removal, use -InstallName with the name printed at install",
        ));
    };
    if let Some(service) = &service {
        service.disable()?;
        service.stop_and_wait()?;
    }
    // Validate any remaining directories before deleting files. Absence is expected when
    // resuming partial cleanup. Any existing service is stopped and cannot race the lease.
    let data = PrivateDir::open_for_removal(&install.data)
        .map_err(|e| io::Error::other(format!("refusing unverified data directory: {e}")))?;
    let private_bin = PrivateDir::open_for_removal(&install.bin)
        .map_err(|e| io::Error::other(format!("refusing unverified binary directory: {e}")))?;
    if let Some(service) = service {
        service.delete()?;
    }
    if let Some(data) = data {
        index::remove_data(data)?;
    }
    if let Some(bin) = private_bin {
        let queued = pending::for_image_directory(&install.bin)?;
        if !pending::has_ordered_deletions(&queued, &install.bin) {
            match bin.remove(IMAGE) {
                Ok(()) => bin.remove_directory()?,
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    bin.defer_image_removal()?
                }
                Err(e) => return Err(e),
            }
        }
    }
    println!("S5 service and data are removed for {}.", install.name);
    for entry in pending::for_image_directory(&install.bin)? {
        println!("S5 reboot entry: {entry}");
    }
    Ok(())
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .filter(|value| !value.contains(['"', '\r', '\n']))
        .ok_or_else(|| invalid("invalid installation path"))
}

fn new_installation(roots: &Roots, name: &str) -> io::Result<Installation> {
    if !fresh_name(name) {
        return Err(invalid("expected a fresh S5 installation name"));
    }
    roots.named(name)
}

fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let roots = Roots::system()?;
    match args.as_slice() {
        ["preview-install", name] => return check_install(&new_installation(&roots, name)?),
        ["preview-uninstall", rest @ ..] if rest.len() <= 1 => {
            match removal_target(&roots, rest.first().copied(), 0) {
                Ok(Some((_, install))) => println!(
                    "S5 removal target: {} and {}",
                    install.bin.display(),
                    install.data.display()
                ),
                Ok(None) => println!(
                    "No registered S5 installation. Existing reboot deletions are left for Windows."
                ),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied && rest.is_empty() => {
                    println!(
                        "The protected helper will read the registered S5 image and data paths at removal time."
                    );
                }
                Err(e) => return Err(e),
            }
            return Ok(());
        }
        _ => (),
    }
    let executable = std::env::current_exe()?;
    let stage_path = executable
        .parent()
        .ok_or_else(|| invalid("missing staging directory"))?;
    let suffix = stage_path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("mdfile-s5-stage-"));
    if stage_path.parent() != Some(roots.program_files.as_path())
        || !suffix.is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(invalid(
            "S5 administration requires the installer’s protected staging directory",
        ));
    }
    let stage = PrivateDir::open(stage_path)?;
    match args.as_slice() {
        ["install", name, sid, drives, idle, memory] => install(
            &stage,
            &new_installation(&roots, name)?,
            sid,
            drives,
            idle,
            memory,
        ),
        ["uninstall", rest @ ..] if rest.len() <= 1 => uninstall(&roots, rest.first().copied()),
        _ => Err(invalid("invalid S5 administration command")),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("S5 administration: {error}");
        std::process::exit(1);
    }
}
