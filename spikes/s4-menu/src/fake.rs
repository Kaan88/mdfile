//! The stand-in helper's canned behaviour (used by the `fakehelper` binary, which the Linux tests
//! drive through the real session code: processes, pipes, deadlines, kills).
//!
//! The canned menu looks like a .zip's on a machine with 7-Zip: an "Open" the shell gives, a
//! separator, 7-Zip's submenu (empty until opened), an owner-drawn entry, an entry with a
//! callback icon, "Send to" (empty until opened) and "Delete".

use std::time::Duration;

use crate::pixels::Alpha;
use crate::protocol::{BuildTimes, Mem, Request, Response};
use crate::tree::{BitmapRef, Filled, Icon, Item, Menu, Raw, Sub, MFT_OWNERDRAW, MFT_SEPARATOR};

/// The command id the fake treats as a slow third-party command (sleeps before answering).
pub const SLOW_CMD: u32 = 99;
pub const SLOW_CMD_MS: u64 = 1500;

fn cmd(pos: u32, id: u32, text: &str, verb: Option<&str>) -> Item {
    let mut it = Item::from_raw(
        pos,
        &Raw {
            id,
            text: text.into(),
            ..Raw::default()
        },
    );
    it.verb = verb.map(String::from);
    it
}

fn sub(pos: u32, text: &str) -> Item {
    let mut it = Item::from_raw(
        pos,
        &Raw {
            has_submenu: true,
            text: text.into(),
            ..Raw::default()
        },
    );
    it.sub = Some(Sub { count_at_build: 0, filled: None });
    it
}

pub fn menu(paths: Vec<String>, cmf: u32) -> Menu {
    let mut open = cmd(0, 1, "&Open", Some("open"));
    open.state.default = true;
    let sep = Item::from_raw(
        1,
        &Raw {
            ftype: MFT_SEPARATOR,
            ..Raw::default()
        },
    );
    let od = Item::from_raw(
        3,
        &Raw {
            ftype: MFT_OWNERDRAW,
            id: 30,
            ..Raw::default()
        },
    );
    let mut np = cmd(4, 40, "Edit with &Notepad++", None);
    np.bitmap = BitmapRef::Real;
    np.icon = Some(Icon {
        w: 1,
        h: 1,
        src_bpp: 32,
        alpha: Alpha::Premultiplied,
        from: "item".into(),
        rgba_b64: crate::b64::encode(&[255, 0, 0, 255]),
    });
    let mut scan = cmd(5, 41, "Scan with Microsoft Defender...", None);
    scan.bitmap = BitmapRef::Callback;
    let items = vec![
        open,
        sep,
        sub(2, "7-Zip"),
        od,
        np,
        scan,
        sub(6, "Send to"),
        cmd(7, 60, "&Delete", Some("delete")),
        cmd(8, SLOW_CMD, "Slow command", Some("slow")),
    ];
    Menu {
        paths,
        taken: 100,
        cmf,
        has_cm2: true,
        has_cm3: true,
        items,
    }
}

pub fn filled(path: &[u32]) -> Option<Filled> {
    let items = match path {
        [2] => vec![cmd(0, 10, "Open archive", Some("open")), cmd(1, 11, "Extract Here", None), cmd(2, 12, "Add to archive...", None)],
        [6] => vec![cmd(0, 20, "Compressed (zipped) folder", None), cmd(1, 21, "Desktop (create shortcut)", None)],
        _ => return None,
    };
    let n = items.len() as u32;
    Some(Filled {
        count_before: 0,
        count_after: n,
        via: "3".into(),
        ms: 2.0,
        items,
    })
}

/// What the fake does with one request. `sleep` is how it stalls (std::thread::sleep in the
/// binary). Returns None when it should exit without answering (the crash hook).
pub fn answer(req: &Request, sleep: &mut dyn FnMut(Duration)) -> Option<Response> {
    let mem = Mem {
        working_set: 8 << 20,
        private: 4 << 20,
    };
    Some(match req.clone() {
        Request::Build { id, paths, cmf, stall_ms, crash, .. } => {
            if crash {
                return None;
            }
            if stall_ms > 0 {
                sleep(Duration::from_millis(stall_ms));
            }
            if paths.is_empty() {
                return Some(Response::Error {
                    id,
                    during: "build".into(),
                    message: "no paths".into(),
                });
            }
            let times = BuildTimes {
                bind_ms: 1.0,
                query_ms: 3.0,
                walk_ms: 1.0,
                total_ms: 5.0,
            };
            Response::Tree {
                id,
                menu: menu(paths, cmf),
                times,
                mem_before: mem,
                mem_after: Mem { private: mem.private + 4096, ..mem },
            }
        }
        Request::Expand { id, path, .. } => match filled(&path) {
            Some(f) => Response::Submenu { id, path, filled: f },
            None => Response::Error {
                id,
                during: "expand".into(),
                message: format!("no submenu at {path:?}"),
            },
        },
        Request::Invoke { id, cmd } => {
            if cmd == SLOW_CMD {
                sleep(Duration::from_millis(SLOW_CMD_MS));
            }
            let verb = crate::tree::find_id(&menu(vec![], 0).items, cmd).and_then(|i| i.verb.clone());
            Response::Invoked { id, cmd, verb, ms: 1.0 }
        }
        Request::Popup { id, .. } => Response::PopupDone {
            id,
            chosen: None,
            verb: None,
            invoked: false,
            got_foreground: true,
            open_ms: 0.0,
        },
        Request::Release { id } => Response::Released { id },
        Request::Quit { id } => Response::Bye { id },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::count;

    #[test]
    fn the_canned_menu_counts_as_designed() {
        let mut m = menu(vec!["a".into()], 0);
        let c = count(&m.items);
        assert_eq!((c.entries, c.owner_drawn, c.submenus, c.submenus_unread, c.icons, c.icon_callbacks), (8, 1, 2, 2, 1, 1));
        for p in crate::tree::unfilled_paths(&m.items, 3) {
            assert!(crate::tree::insert_filled(&mut m.items, &p, filled(&p).unwrap()));
        }
        let c = count(&m.items);
        assert_eq!((c.entries, c.late_filled, c.submenus_unread, c.duplicates), (13, 2, 0, 3));
    }

    #[test]
    fn hooks_stall_and_crash() {
        let mut slept = Duration::ZERO;
        let r = answer(
            &Request::Build {
                id: 1,
                paths: vec!["a".into()],
                cmf: 0,
                icons: true,
                stall_ms: 700,
                crash: false,
            },
            &mut |d| slept += d,
        );
        assert!(matches!(r, Some(Response::Tree { id: 1, .. })));
        assert_eq!(slept, Duration::from_millis(700));
        assert!(answer(
            &Request::Build {
                id: 2,
                paths: vec!["a".into()],
                cmf: 0,
                icons: true,
                stall_ms: 0,
                crash: true
            },
            &mut |_| {}
        )
        .is_none());
        let r = answer(&Request::Invoke { id: 3, cmd: 60 }, &mut |_| {});
        assert_eq!(
            r,
            Some(Response::Invoked {
                id: 3,
                cmd: 60,
                verb: Some("delete".into()),
                ms: 1.0
            })
        );
    }
}
