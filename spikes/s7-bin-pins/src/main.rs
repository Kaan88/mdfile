mod direct;
mod local;
#[allow(dead_code)]
mod recycle;
#[allow(dead_code)]
mod reg;
mod shell;
mod ticket;

use std::fs;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn fixture_scope(path: &Path) -> Result<()> {
    let roots = [std::env::temp_dir().join("s7-spike"), PathBuf::from(r"D:\s7-spike")];
    for root in roots {
        if let Ok(relative) = path.strip_prefix(&root) {
            if relative.components().next().is_none()
                || !relative.components().all(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with("s7-test-")))
            {
                break;
            }
            return Ok(());
        }
    }
    Err("path is outside the S7 fixture roots or has a non-test component".into())
}

fn fixture(path: &Path) -> Result<()> {
    fixture_scope(path)?;
    // Reject links at the fixture and every ancestor leading to it.
    for entry in path.ancestors() {
        if fs::symlink_metadata(entry)?.file_attributes() & 0x400 != 0 {
            return Err("unexpected reparse point in fixture path".into());
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next().ok_or("missing command")?;
    let path = PathBuf::from(args.next().ok_or("missing path")?);
    if matches!(command.to_str(), Some("sprawl" | "shell" | "remove-orphan"))
        && std::env::var("S7_DISPOSABLE_PROFILE").as_deref() != Ok("1")
    {
        return Err("mutation requires an exclusively used disposable profile".into());
    }
    if command == "remove-orphan" {
        fixture(&path)?;
        let payload = args.next().and_then(|value| value.into_string().ok()).ok_or("missing $R name")?;
        let hex = args.next().and_then(|value| value.into_string().ok()).ok_or("missing receipt")?;
        if args.next().is_some() {
            return Err("too many arguments".into());
        }
        return ticket::remove_orphan(&path, &payload, &hex);
    }
    if command == "receipt-identity" {
        // The original name is absent while its payload is in the bin.
        fixture_scope(&path)?;
        let requested = PathBuf::from(args.next().ok_or("missing requested payload path")?);
        let payload = args.next().and_then(|value| value.into_string().ok()).ok_or("missing $R name")?;
        let hex = args.next().and_then(|value| value.into_string().ok()).ok_or("missing receipt")?;
        if args.next().is_some() {
            return Err("too many arguments".into());
        }
        return ticket::payload_identity(&path, &requested, &payload, &hex);
    }
    let share = args.next().unwrap_or_default();
    if args.next().is_some() {
        return Err("too many arguments".into());
    }

    if command == "probe" {
        let bin = recycle::bin_for(&path)?;
        let held = recycle::held(bin.path())?;
        println!("drive={} held={} room={}", bin.drive, held, bin.room);
        return Ok(());
    }

    fixture(&path)?;
    if command == "identity" {
        return direct::identity(&path);
    }
    let held = match share.to_str() {
        Some("share-delete") => Some(fs::OpenOptions::new().read(true).share_mode(7).open(&path)?),
        Some("no-share-delete") => Some(fs::OpenOptions::new().read(true).share_mode(3).open(&path)?),
        Some("") => None,
        _ => return Err("unknown fixture handle mode".into()),
    };

    let start = Instant::now();
    let outcome = if command == "sprawl" {
        direct::recycle(&path)
    } else if command == "shell" {
        shell::recycle(&path)
    } else {
        Err("unknown command".into())
    };
    println!("elapsed_us={}", start.elapsed().as_micros());
    drop(held);
    outcome
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
