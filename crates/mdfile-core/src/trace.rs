//! Startup trace and pre-first-frame guard (PLAN §1).
//!
//! PLAN §1 rule: before the first frame the process reads its settings file, its cached sidebar
//! and its icon cache, and nothing else. No COM, no shell, no network, no file-system call on a
//! path the user chose. A test fails when a new stage appears in the trace before `"first_frame"`.

use std::fmt;
use std::time::Instant;

/// The stage name marking the first visible presented frame.
pub const FIRST_FRAME: &str = "first_frame";

/// Stages permitted before [`FIRST_FRAME`] in M1 task 1.
///
/// Later M1 tasks that add settings, sidebar cache, or icon cache reads (the only pre-first-frame
/// I/O permitted by PLAN §1) must explicitly extend this list and review its cost.
pub const ALLOWED_BEFORE_FIRST_FRAME: &[&str] = &["main", "window", "first_draw"];

/// One recorded timestamp in the startup trace.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceMark {
    pub stage: &'static str,
    /// Milliseconds elapsed since the trace origin (process creation when available, else `main`).
    pub at_ms: f64,
}

/// Failure returned by [`StartupTrace::verify_before_first_frame`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceViolation {
    /// The trace never recorded [`FIRST_FRAME`].
    MissingFirstFrame,
    /// One or more stages outside the allowlist appeared before [`FIRST_FRAME`].
    UnexpectedBeforeFirstFrame(Vec<&'static str>),
}

impl fmt::Display for TraceViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFirstFrame => write!(f, "startup trace is missing '{FIRST_FRAME}' mark"),
            Self::UnexpectedBeforeFirstFrame(stages) => write!(
                f,
                "unexpected stage(s) before '{FIRST_FRAME}': {}",
                stages.join(", ")
            ),
        }
    }
}

impl std::error::Error for TraceViolation {}

/// Ordered startup marks recorded from process start through and past the first frame.
#[derive(Clone, Debug)]
pub struct StartupTrace {
    origin: Instant,
    origin_from_process_start: bool,
    marks: Vec<TraceMark>,
}

impl StartupTrace {
    pub fn new(origin: Instant, origin_from_process_start: bool) -> Self {
        Self {
            origin,
            origin_from_process_start,
            marks: Vec::with_capacity(8),
        }
    }

    /// Records `stage` at `at` if it has not been recorded yet.
    pub fn mark(&mut self, stage: &'static str, at: Instant) {
        if self.marks.iter().any(|m| m.stage == stage) {
            return;
        }
        let at_ms = at.saturating_duration_since(self.origin).as_secs_f64() * 1000.0;
        self.marks.push(TraceMark { stage, at_ms });
    }

    /// Records `stage` at `Instant::now()` if it has not been recorded yet.
    pub fn mark_now(&mut self, stage: &'static str) {
        self.mark(stage, Instant::now());
    }

    pub fn marks(&self) -> &[TraceMark] {
        &self.marks
    }

    pub fn origin_from_process_start(&self) -> bool {
        self.origin_from_process_start
    }

    /// Returns the elapsed milliseconds of [`FIRST_FRAME`], if recorded.
    pub fn first_frame_ms(&self) -> Option<f64> {
        self.marks
            .iter()
            .find(|m| m.stage == FIRST_FRAME)
            .map(|m| m.at_ms)
    }

    /// Returns all stage names recorded strictly before [`FIRST_FRAME`], or `None` if
    /// [`FIRST_FRAME`] has not been recorded.
    pub fn stages_before_first_frame(&self) -> Option<Vec<&'static str>> {
        let pos = self.marks.iter().position(|m| m.stage == FIRST_FRAME)?;
        Some(self.marks[..pos].iter().map(|m| m.stage).collect())
    }

    /// Checks that [`FIRST_FRAME`] was recorded and every stage before it is in `allowed`.
    pub fn verify_before_first_frame(&self, allowed: &[&str]) -> Result<(), TraceViolation> {
        let before = self
            .stages_before_first_frame()
            .ok_or(TraceViolation::MissingFirstFrame)?;
        let unexpected: Vec<&'static str> = before
            .into_iter()
            .filter(|s| !allowed.contains(s))
            .collect();
        if unexpected.is_empty() {
            Ok(())
        } else {
            Err(TraceViolation::UnexpectedBeforeFirstFrame(unexpected))
        }
    }

    /// Formats the trace as a single-line JSON object for measurement scripts and logs.
    pub fn format_json(&self) -> String {
        let mut out = String::from("{\"origin\":\"");
        out.push_str(if self.origin_from_process_start {
            "process_start"
        } else {
            "main"
        });
        out.push_str("\",\"marks\":[");
        for (i, m) in self.marks.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"stage\":\"{}\",\"ms\":{:.2}}}",
                m.stage, m.at_ms
            ));
        }
        out.push_str("]}");
        out
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn allowed_stages_before_first_frame_pass() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, true);
        trace.mark("main", t0 + Duration::from_millis(1));
        trace.mark("window", t0 + Duration::from_millis(5));
        trace.mark("first_draw", t0 + Duration::from_millis(10));
        trace.mark(FIRST_FRAME, t0 + Duration::from_millis(18));
        // Stages after first_frame are unconstrained by the pre-first-frame rule.
        trace.mark("theme_watch", t0 + Duration::from_millis(19));

        assert_eq!(
            trace.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME),
            Ok(())
        );
        assert_eq!(trace.first_frame_ms(), Some(18.0));
    }

    #[test]
    fn new_stage_before_first_frame_fails() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, true);
        trace.mark("main", t0);
        trace.mark("window", t0 + Duration::from_millis(2));
        trace.mark("com_init", t0 + Duration::from_millis(4));
        trace.mark("first_draw", t0 + Duration::from_millis(6));
        trace.mark(FIRST_FRAME, t0 + Duration::from_millis(12));

        assert_eq!(
            trace.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME),
            Err(TraceViolation::UnexpectedBeforeFirstFrame(vec!["com_init"]))
        );
    }

    #[test]
    fn missing_first_frame_fails() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, false);
        trace.mark("main", t0);
        trace.mark("window", t0 + Duration::from_millis(3));

        assert_eq!(
            trace.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME),
            Err(TraceViolation::MissingFirstFrame)
        );
    }

    #[test]
    fn duplicate_stage_keeps_first_timestamp() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, true);
        trace.mark("first_draw", t0 + Duration::from_millis(5));
        trace.mark("first_draw", t0 + Duration::from_millis(20));

        assert_eq!(trace.marks().len(), 1);
        assert_eq!(trace.marks()[0].at_ms, 5.0);
    }

    #[test]
    fn format_json_contains_origin_and_marks() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, true);
        trace.mark("main", t0 + Duration::from_millis(2));
        trace.mark(FIRST_FRAME, t0 + Duration::from_millis(15));

        let json = trace.format_json();
        assert!(json.contains("\"origin\":\"process_start\""));
        assert!(json.contains("\"stage\":\"main\""));
        assert!(json.contains("\"stage\":\"first_frame\""));
    }
}
