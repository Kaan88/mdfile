//! What the OLE callbacks tell the application, and the one thing they cannot do alone: ask for
//! a frame now. No toolkit types here, so `ole.rs` stays free of them.

use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use s3_logic::drag::{Dirty, Dropped, Lit};

pub fn trace(t0: Instant, line: std::fmt::Arguments<'_>) {
    crate::diagnostics::line(format_args!("{:7.3}s  {line}", t0.elapsed().as_secs_f32()));
}

pub fn highlight(lit: Option<Lit>) -> String {
    lit.map_or_else(
        || "no row lit".into(),
        |l| format!("row {}: {}", l.row, s3_logic::effect::label(l.effect)),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HoverPoint {
    pub screen: (i32, i32),
    pub row: usize,
    pub changed_at: Instant,
}

/// How often a callback asked for a frame it could not have (no host hook yet).
static WANTED: AtomicU32 = AtomicU32::new(0);

/// How many times [`FrameNow::call`] ran with nothing behind it.
pub fn wanted_frames() -> u32 {
    WANTED.load(Ordering::Relaxed)
}

/// PROPOSED host hook, as a handle the OLE callbacks can hold: "draw a frame now, from here".
///
/// The host would give it out (`Cx::frame_now_handle`) and honour it only while it is inside a
/// call the application made through `Cx::modal` (see `proposed.rs`). Until the host has it,
/// [`FrameNow::stopgap`] stands in and does nothing but count, so a run can say how often the
/// target wanted a frame during a drag that it could not have.
#[derive(Clone)]
pub struct FrameNow(Option<Rc<dyn Fn()>>);

impl FrameNow {
    /// The stand-in: nothing behind it.
    pub fn stopgap() -> FrameNow {
        FrameNow(None)
    }

    /// What the host's hook would be given: a function that draws the damage and presents it.
    #[allow(dead_code)] // no host to make one yet
    pub fn from_host(f: Rc<dyn Fn()>) -> FrameNow {
        FrameNow(Some(f))
    }

    pub fn call(&self) {
        match &self.0 {
            Some(f) => f(),
            None => {
                WANTED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// The application's side of the drop target and the drag source. Every closure runs on the UI
/// thread, inside an OLE call: it must be quick, and it must not touch the application's own
/// state (the host holds that borrowed while a drag it started is running). It sends a message
/// through the host's `Proxy`, or changes a `RefCell` the application shares.
pub struct Hooks {
    pub t0: Instant,
    pub hover: Mutex<Option<HoverPoint>>,
    /// The rows to draw again after a `DragEnter`, `DragOver`, `DragLeave` or `Drop`.
    pub changed: Box<dyn Fn(Dirty, Option<Lit>)>,
    /// Files dropped on the window, copied into owned strings before the data object is let go.
    pub dropped: Box<dyn Fn(Vec<String>, Dropped)>,
    /// Called after each of those, and from the drag source's `QueryContinueDrag`.
    pub frame_now: FrameNow,
}
