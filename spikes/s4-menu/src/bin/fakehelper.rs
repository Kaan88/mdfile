//! A stand-in for `helper` with canned menus (s4_menu::fake), for the Linux tests and for trying
//! the driver anywhere. `--noise` prints lines that are not protocol, as a chatty extension would.

use std::io::{BufRead, Write};
use std::time::Duration;

use s4_menu::protocol::{decode, encode, Line, Mem, Request, Response};

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let enabled = |flag: &str| args.iter().any(|arg| arg == flag);
    let noise = enabled("--noise");
    let out = std::io::stdout();
    let say = |s: &str| {
        let mut o = out.lock();
        let _ = writeln!(o, "{s}");
        let _ = o.flush();
    };
    if noise {
        say("some extension says hello");
    }
    if enabled("--no-ready") {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    say(&encode(&Response::Ready {
        pid: std::process::id(),
        mem: Mem::default(),
    }));
    if enabled("--block-stdin") {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if enabled("--close-stdout") {
        close_stdout();
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let req = match decode::<Request>(&line) {
            Line::Msg(r) => r,
            Line::Noise(_) | Line::Bad(_) => continue,
        };
        if noise {
            say(&format!("chatter while working on {}", req.name()));
        }
        match s4_menu::fake::answer(&req, &mut std::thread::sleep) {
            None => std::process::exit(3), // the crash hook
            Some(r) => {
                let bye = matches!(r, Response::Bye { .. });
                say(&encode(&r));
                if bye {
                    if enabled("--bye-then-stall") {
                        std::thread::sleep(Duration::from_secs(30));
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(windows)]
fn close_stdout() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    unsafe { CloseHandle(HANDLE(std::io::stdout().as_raw_handle())) }.unwrap();
}

#[cfg(unix)]
fn close_stdout() {
    unsafe extern "C" {
        fn close(fd: i32) -> i32;
    }
    assert_eq!(unsafe { close(1) }, 0);
}
