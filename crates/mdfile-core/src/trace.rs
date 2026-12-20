//! Startup trace and pre-first-frame guard (PLAN §1).
//!
//! PLAN §1 rule: before the first frame the process reads its settings file, its cached sidebar
//! and its icon cache, and nothing else. No COM, no shell, no network, no file-system call on a
//! path the user chose. A test fails when a new stage appears in the trace before `"first_frame"`.

use std::fmt;
use std::time::Instant;

/// The stage name marking the first visible presented frame.
pub const FIRST_FRAME: &str = "first_frame";

/// Stages permitted before [`FIRST_FRAME`] through M1 task 13.
///
/// Later M1 tasks that add sidebar cache or icon cache reads (the remaining pre-first-frame
/// I/O permitted by PLAN §1) must explicitly extend this list and review its cost.
pub const ALLOWED_BEFORE_FIRST_FRAME: &[&str] = &["main", "window", "settings", "first_draw"];

/// Returns true if `stage` is a valid trace identifier (`[a-z0-9_]+`).
pub fn is_valid_stage(stage: &str) -> bool {
    !stage.is_empty()
        && stage
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// One recorded timestamp in the startup trace.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceMark {
    pub stage: &'static str,
    /// Milliseconds elapsed since the trace origin (process creation when available, else `main`).
    pub at_ms: f64,
}

/// Parsed representation of [`StartupTrace::format_json`] output.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedTrace {
    pub origin: String,
    pub marks: Vec<(String, f64)>,
}

impl ParsedTrace {
    /// Returns the elapsed milliseconds of [`FIRST_FRAME`], if present.
    pub fn first_frame_ms(&self) -> Option<f64> {
        self.marks
            .iter()
            .find(|(stage, _)| stage == FIRST_FRAME)
            .map(|(_, ms)| *ms)
    }

    /// Checks that [`FIRST_FRAME`] is present and every stage before it is in `allowed`.
    pub fn verify_before_first_frame(&self, allowed: &[&str]) -> Result<(), TraceViolation> {
        let pos = self
            .marks
            .iter()
            .position(|(stage, _)| stage == FIRST_FRAME)
            .ok_or(TraceViolation::MissingFirstFrame)?;
        let unexpected: Vec<String> = self.marks[..pos]
            .iter()
            .filter(|(stage, _)| !allowed.contains(&stage.as_str()))
            .map(|(stage, _)| stage.clone())
            .collect();
        if unexpected.is_empty() {
            Ok(())
        } else {
            Err(TraceViolation::UnexpectedBeforeFirstFrame(unexpected))
        }
    }
}

/// Failure returned by [`StartupTrace::verify_before_first_frame`] and
/// [`ParsedTrace::verify_before_first_frame`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceViolation {
    /// The trace never recorded [`FIRST_FRAME`].
    MissingFirstFrame,
    /// One or more stages outside the allowlist appeared before [`FIRST_FRAME`].
    UnexpectedBeforeFirstFrame(Vec<String>),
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
    ///
    /// Panics if `stage` is not a valid `[a-z0-9_]+` identifier.
    pub fn mark(&mut self, stage: &'static str, at: Instant) {
        assert!(
            is_valid_stage(stage),
            "startup trace stage must match [a-z0-9_]+: {stage:?}"
        );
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
        let unexpected: Vec<String> = before
            .into_iter()
            .filter(|s| !allowed.contains(s))
            .map(str::to_owned)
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
            debug_assert!(is_valid_stage(m.stage));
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

/// Returns true if `s` is a valid non-negative JSON number (RFC 8259, no leading `+` or `-`,
/// no leading zeroes like `01`, no `.5`, `1.`, `NaN`, or `inf`).
fn is_valid_nonneg_json_number(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    // Integer part: "0" or [1-9][0-9]*
    if bytes[i] == b'0' {
        i += 1;
    } else if bytes[i].is_ascii_digit() {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return false;
    }
    // Optional fraction: "." [0-9]+
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    // Optional exponent: ("e" | "E") ("+" | "-")? [0-9]+
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == bytes.len()
}

/// Parses a single-line JSON trace emitted by [`StartupTrace::format_json`].
pub fn parse_json(input: &str) -> Result<ParsedTrace, String> {
    let s = input.trim();
    let rest = s
        .strip_prefix("{\"origin\":\"")
        .ok_or_else(|| format!("missing origin prefix in {s:?}"))?;
    let (origin, rest) = rest
        .split_once("\",\"marks\":[")
        .ok_or_else(|| format!("missing marks array in {s:?}"))?;
    if !is_valid_stage(origin) {
        return Err(format!("invalid origin identifier: {origin:?}"));
    }
    let body = rest
        .strip_suffix("]}")
        .ok_or_else(|| format!("missing closing '}}' in {s:?}"))?;

    let mut marks = Vec::new();
    if !body.is_empty() {
        let mut cur = body;
        loop {
            let entry = cur
                .strip_prefix("{\"stage\":\"")
                .ok_or_else(|| format!("expected mark object at {cur:?}"))?;
            let (stage, after_stage) = entry
                .split_once("\",\"ms\":")
                .ok_or_else(|| format!("missing ms field at {entry:?}"))?;
            if !is_valid_stage(stage) {
                return Err(format!("invalid stage identifier: {stage:?}"));
            }
            let (ms_str, after_obj) = after_stage
                .split_once('}')
                .ok_or_else(|| format!("unterminated mark object at {after_stage:?}"))?;
            if !is_valid_nonneg_json_number(ms_str) {
                return Err(format!("invalid JSON number: {ms_str:?}"));
            }
            let ms: f64 = ms_str
                .parse()
                .map_err(|e| format!("invalid ms value {ms_str:?}: {e}"))?;
            if !ms.is_finite() || ms < 0.0 {
                return Err(format!("non-finite or negative ms value: {ms}"));
            }
            marks.push((stage.to_owned(), ms));
            if after_obj.is_empty() {
                break;
            }
            cur = after_obj
                .strip_prefix(',')
                .ok_or_else(|| format!("expected ',' between marks at {after_obj:?}"))?;
        }
    }

    Ok(ParsedTrace {
        origin: origin.to_owned(),
        marks,
    })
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
            Err(TraceViolation::UnexpectedBeforeFirstFrame(vec![
                "com_init".to_owned()
            ]))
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
    fn format_json_round_trips_through_parser() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, true);
        trace.mark("main", t0 + Duration::from_millis(2));
        trace.mark("window", t0 + Duration::from_millis(6));
        trace.mark("first_draw", t0 + Duration::from_millis(9));
        trace.mark(FIRST_FRAME, t0 + Duration::from_millis(15));

        let json = trace.format_json();
        let parsed = parse_json(&json).expect("valid trace json");
        assert_eq!(parsed.origin, "process_start");
        assert_eq!(parsed.marks.len(), 4);
        assert_eq!(parsed.marks[0], ("main".to_owned(), 2.0));
        assert_eq!(parsed.first_frame_ms(), Some(15.0));
        assert_eq!(
            parsed.verify_before_first_frame(ALLOWED_BEFORE_FIRST_FRAME),
            Ok(())
        );
    }

    #[test]
    fn stage_identifier_validation_rejects_non_identifiers() {
        assert!(is_valid_stage("first_frame"));
        assert!(is_valid_stage("stage_2"));
        assert!(!is_valid_stage(""));
        assert!(!is_valid_stage("FirstFrame"));
        assert!(!is_valid_stage("bad\"quote"));
        assert!(!is_valid_stage("bad space"));
        assert!(!is_valid_stage("bad-dash"));
    }

    #[test]
    #[should_panic(expected = "startup trace stage must match [a-z0-9_]+")]
    fn marking_invalid_stage_panics() {
        let t0 = Instant::now();
        let mut trace = StartupTrace::new(t0, true);
        trace.mark("bad\"stage", t0);
    }

    #[test]
    fn parse_json_rejects_non_json_numbers() {
        for bad in ["+12.5", "-1.0", "01", ".5", "1.", "NaN", "inf", " 1.0"] {
            let raw =
                format!("{{\"origin\":\"main\",\"marks\":[{{\"stage\":\"main\",\"ms\":{bad}}}]}}");
            assert!(
                parse_json(&raw).is_err(),
                "expected parse_json to reject {bad:?}"
            );
        }
    }
}
