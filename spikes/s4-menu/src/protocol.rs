//! The driver ↔ helper protocol: one JSON object per line, each line prefixed with `@s4 `.
//!
//! The prefix is there because the helper's stdout is shared with every shell extension it loads:
//! a handler that prints (some do, in debug builds) must not break the protocol. Lines without the
//! prefix are reported as noise and counted. (mdfile itself will use a named pipe, PLAN §5.2.)

use serde::{Deserialize, Serialize};

use crate::tree::{Filled, Menu};

pub const PREFIX: &str = "@s4 ";

/// Driver → helper. Every request carries an id, echoed in its answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Build the menu for `paths` (one selection; all must share a parent) and walk it.
    /// Replaces the menu kept from an earlier build.
    Build {
        id: u64,
        paths: Vec<String>,
        /// `QueryContextMenu` flags. 0 = CMF_NORMAL (Sprawl's); 0x100 adds the extended verbs.
        cmf: u32,
        /// Read icon pixels (off to time the walk without them).
        icons: bool,
        /// Test hook: sleep this long after `QueryContextMenu`, as a hung extension would.
        #[serde(default)]
        stall_ms: u64,
        /// Test hook: abort the process after `QueryContextMenu`, as a crashing extension would.
        #[serde(default)]
        crash: bool,
    },
    /// Fill the submenu at `path` (positions from the root) by sending `WM_INITMENUPOPUP`.
    Expand { id: u64, path: Vec<u32>, icons: bool },
    /// Run the command with this `wID` from the kept menu.
    Invoke { id: u64, cmd: u32 },
    /// The fallback: show the native popup for `paths` at screen point (x, y) and run what is
    /// chosen when `invoke` is true. `owner` is the main window (as a number) or 0;
    /// `foreign_owner` makes the helper's popup window owned by it (attaches the input queues).
    Popup {
        id: u64,
        paths: Vec<String>,
        cmf: u32,
        x: i32,
        y: i32,
        owner: i64,
        foreign_owner: bool,
        invoke: bool,
        #[serde(default)]
        stall_ms: u64,
    },
    /// Drop the kept menu (mdfile's menu closed).
    Release { id: u64 },
    /// Exit.
    Quit { id: u64 },
}

impl Request {
    pub fn id(&self) -> u64 {
        match self {
            Request::Build { id, .. } | Request::Expand { id, .. } | Request::Invoke { id, .. } | Request::Popup { id, .. } | Request::Release { id } | Request::Quit { id } => *id,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Request::Build { .. } => "build",
            Request::Expand { .. } => "expand",
            Request::Invoke { .. } => "invoke",
            Request::Popup { .. } => "popup",
            Request::Release { .. } => "release",
            Request::Quit { .. } => "quit",
        }
    }
}

/// The helper's memory, from `GetProcessMemoryInfo` (bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mem {
    pub working_set: u64,
    pub private: u64,
}

/// Where the time of a build went (milliseconds, measured inside the helper).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct BuildTimes {
    /// Parse the paths, bind the parent, `GetUIObjectOf`.
    pub bind_ms: f64,
    /// `QueryContextMenu` (the extensions' own time).
    pub query_ms: f64,
    /// Walk the `HMENU`: text, state, verbs, icons.
    pub walk_ms: f64,
    pub total_ms: f64,
}

/// Helper → driver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Response {
    /// Sent once at start, before any request is read.
    Ready {
        pid: u32,
        mem: Mem,
    },
    Tree {
        id: u64,
        menu: Menu,
        times: BuildTimes,
        mem_before: Mem,
        mem_after: Mem,
    },
    Submenu {
        id: u64,
        path: Vec<u32>,
        filled: Filled,
    },
    Invoked {
        id: u64,
        cmd: u32,
        verb: Option<String>,
        ms: f64,
    },
    /// All preparation is done and the helper is entering the native tracking loop.
    PopupReady {
        id: u64,
    },
    PopupTrackingEnded {
        id: u64,
    },
    PopupInvoking {
        id: u64,
    },
    PopupDone {
        id: u64,
        /// The chosen `wID`, or None when dismissed.
        chosen: Option<u32>,
        verb: Option<String>,
        invoked: bool,
        /// `SetForegroundWindow` on the helper's window succeeded before the popup.
        got_foreground: bool,
        /// How long the popup was open (ms).
        open_ms: f64,
    },
    Released {
        id: u64,
    },
    Bye {
        id: u64,
    },
    Error {
        id: u64,
        during: String,
        message: String,
    },
}

impl Response {
    /// The request this answers (None for `Ready`).
    pub fn id(&self) -> Option<u64> {
        match self {
            Response::Ready { .. } => None,
            Response::Tree { id, .. }
            | Response::Submenu { id, .. }
            | Response::Invoked { id, .. }
            | Response::PopupReady { id, .. }
            | Response::PopupTrackingEnded { id, .. }
            | Response::PopupInvoking { id, .. }
            | Response::PopupDone { id, .. }
            | Response::Released { id }
            | Response::Bye { id }
            | Response::Error { id, .. } => Some(*id),
        }
    }
}

pub fn encode<T: Serialize>(msg: &T) -> String {
    // serde_json never fails on these types (no maps with non-string keys)
    format!("{PREFIX}{}", serde_json::to_string(msg).expect("protocol types serialize"))
}

/// One line read from the other side.
#[derive(Debug, PartialEq)]
pub enum Line<T> {
    Msg(T),
    /// Not ours: a line without the prefix (an extension's output, a panic message).
    Noise(String),
    /// Ours but not understood.
    Bad(String),
}

pub fn decode<T: for<'de> Deserialize<'de>>(line: &str) -> Line<T> {
    let line = line.trim_end_matches(['\r', '\n']);
    match line.strip_prefix(PREFIX) {
        None => Line::Noise(line.to_string()),
        Some(json) => match serde_json::from_str(json) {
            Ok(m) => Line::Msg(m),
            Err(e) => Line::Bad(format!("{e}: {json}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_keep_their_id() {
        let reqs = [
            Request::Build {
                id: 1,
                paths: vec![r"C:\x\a.txt".into(), r"C:\x\b.txt".into()],
                cmf: 0x100,
                icons: true,
                stall_ms: 0,
                crash: false,
            },
            Request::Expand {
                id: 2,
                path: vec![3, 0],
                icons: false,
            },
            Request::Invoke { id: 3, cmd: 17 },
            Request::Popup {
                id: 4,
                paths: vec![r"C:\".into()],
                cmf: 0,
                x: -5,
                y: 10,
                owner: 0x1234,
                foreign_owner: true,
                invoke: false,
                stall_ms: 0,
            },
            Request::Release { id: 5 },
            Request::Quit { id: 6 },
        ];
        for (n, r) in reqs.iter().enumerate() {
            let line = encode(r);
            assert!(line.starts_with("@s4 {\"op\":\""), "{line}");
            assert!(!line.contains('\n'));
            assert_eq!(decode::<Request>(&line), Line::Msg(r.clone()));
            assert_eq!(r.id(), n as u64 + 1);
        }
    }

    #[test]
    fn test_hooks_default_to_off() {
        let r: Line<Request> = decode(r#"@s4 {"op":"build","id":9,"paths":["C:\\a"],"cmf":0,"icons":false}"#);
        assert_eq!(
            r,
            Line::Msg(Request::Build {
                id: 9,
                paths: vec![r"C:\a".into()],
                cmf: 0,
                icons: false,
                stall_ms: 0,
                crash: false
            })
        );
    }

    #[test]
    fn noise_and_garbage_are_told_apart() {
        assert_eq!(decode::<Response>("7-Zip debug: hello\r\n"), Line::Noise("7-Zip debug: hello".into()));
        assert!(matches!(decode::<Response>("@s4 {\"op\":\"nope\"}"), Line::Bad(_)));
        assert!(matches!(decode::<Response>("@s4 not json"), Line::Bad(_)));
        let ok = encode(&Response::Ready {
            pid: 42,
            mem: Mem { working_set: 1, private: 2 },
        });
        assert_eq!(
            decode::<Response>(&format!("{ok}\r\n")),
            Line::Msg(Response::Ready {
                pid: 42,
                mem: Mem { working_set: 1, private: 2 }
            })
        );
    }

    #[test]
    fn responses_name_their_request() {
        assert_eq!(Response::Ready { pid: 1, mem: Mem::default() }.id(), None);
        assert_eq!(
            Response::Error {
                id: 7,
                during: "build".into(),
                message: "x".into()
            }
            .id(),
            Some(7)
        );
        assert_eq!(Response::Bye { id: 8 }.id(), Some(8));
    }
}
