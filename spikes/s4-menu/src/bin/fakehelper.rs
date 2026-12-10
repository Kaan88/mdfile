//! A stand-in for `helper` with canned menus (s4_menu::fake), for the Linux tests and for trying
//! the driver anywhere. `--noise` prints lines that are not protocol, as a chatty extension would.

use std::io::{BufRead, Write};

use s4_menu::protocol::{decode, encode, Line, Mem, Request, Response};

fn main() {
    let noise = std::env::args().any(|a| a == "--noise");
    let out = std::io::stdout();
    let say = |s: &str| {
        let mut o = out.lock();
        let _ = writeln!(o, "{s}");
        let _ = o.flush();
    };
    if noise {
        say("some extension says hello");
    }
    say(&encode(&Response::Ready {
        pid: std::process::id(),
        mem: Mem::default(),
    }));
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
                    return;
                }
            }
        }
    }
}
